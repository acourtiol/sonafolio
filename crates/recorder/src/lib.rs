//! Capture thread ownership and storage for a standalone Sonafolio recording.
mod browser;
mod capture_health;
mod disk_space;
pub use disk_space::available_bytes;
mod flac;
mod import;
mod live;
mod live_voice;
mod power;
mod recovery_legacy;
mod recovery_wav;
mod remote;
pub mod retranscribe;
mod speaker_hints;
mod store;
mod teams_slides;
pub use capture_health::CaptureHealthSnapshot;
use capture_health::{CaptureHealth, CaptureLeg, HealthEvent};
pub use import::{
    ImportDate, ImportOptions, import_media, import_media_into_collections,
    import_media_with_options, import_wav, suggested_import_time,
};
pub use live::{Caption, CaptionSnapshot, CaptionSource, CaptionStatus, live_pilot_cue_coverage};
use live::{LiveCaptions, LiveFeed};
pub use live_voice::{LiveSpeaker, LiveSpeakerSpan, RememberedVoiceStatus, caption_speaker};
use live_voice::{Update as VoiceUpdate, VoiceConfig};
pub use power::PowerControl;
use remote::{MeetingCapture, NativeInput};
pub use remote::{PlaybackOpenError, RemoteAudio, RemoteChange};
pub use speaker_hints::NativeCueProblem;
pub use store::{AudioCheck, RecoveryIssue, RecoveryReport, recover_library};
pub use teams_slides::{TeamsSlidePreview, TeamsSlides, TeamsSlidesPhase, TeamsSlidesSnapshot};
pub type PresentationCapture = TeamsSlides;
pub type PresentationCapturePreview = TeamsSlidePreview;
pub type PresentationCapturePhase = TeamsSlidesPhase;
pub type PresentationCaptureSnapshot = TeamsSlidesSnapshot;

#[cfg(target_os = "linux")]
pub use sonafolio_capture::playback_monitor_available;

pub use sonafolio_capture::{
    AudioActivity, CaptureWindow, MeetingAppMute, MeetingMicrophoneState, MeetingMuteAccess,
    MicrophoneActivity, MicrophoneInventory, ProcessChoice, RemoteTarget, SlideRegion, TeamsWindow,
    meeting_app_mute, meeting_mute_access, microphone_activity, microphones, playback_activity,
    presentation_windows, request_meeting_mute_access, running_processes,
    supports_microphone_activity, supports_presentations, supports_teams_slides, teams_windows,
};
use sonafolio_capture::{AudioSource, Capture, CaptureEvent, MicrophoneSelection};
use sonafolio_notebook::{MomentKind, NotebookMoment, matters, vocabulary};
use sonafolio_speech::Configuration;
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};
use store::SessionWriter;
use teams_slides::{SaveSlide, SlideSession, StartSlides};

const CAPTURE_EVENT_CAPACITY: usize = 64;
const RESUME_RETRY_INITIAL: Duration = Duration::from_millis(250);
const RESUME_RETRY_MAX: Duration = Duration::from_secs(10);

/// Audio saved with a new notebook. Original imported files retain their provenance
/// under every choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AudioRetention {
    #[default]
    Flac,
    Wav,
    TranscriptOnly,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LocalIdentity {
    pub name: String,
    pub role: Option<String>,
}

pub struct RecordingOptions {
    pub library: PathBuf,
    pub title: Option<String>,
    pub calendar_series_id: Option<String>,
    pub remote: RemoteAudio,
    pub browser_companion: bool,
    pub provisional_chrome_start: bool,
    pub microphone: Option<String>,
    /// False starts only the explicitly selected meeting source or paired browser.
    pub microphone_enabled: bool,
    pub live_captions: bool,
    pub matter_ids: Vec<String>,
    pub identity: LocalIdentity,
    pub speech: Option<Configuration>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Recording,
    Paused,
    Finalizing,
    Transcribing,
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub phase: Phase,
    pub elapsed: Duration,
    pub notice: Option<String>,
    /// Persistent low-disk warning state for the current recording.
    pub low_disk_space: bool,
    pub microphone: Option<String>,
    pub microphone_fell_back: bool,
    pub levels: AudioLevels,
    /// Optional provisional name observed in the currently selected meeting.
    pub speaker_hint: Option<String>,
    pub native_speaker_problem: Option<NativeCueProblem>,
    pub remembered_voices: Option<RememberedVoiceStatus>,
    pub live_speakers_enabled: bool,
    pub live_speaker_spans: Arc<Vec<LiveSpeakerSpan>>,
    /// Intentional microphone state, after the capture worker acknowledges the transition.
    pub microphone_muted: bool,
    /// False when the user explicitly chose meeting-audio-only recording.
    pub microphone_included: bool,
    /// The open input device reports that its endpoint is muted.
    pub microphone_device_muted: bool,
    /// True while the worker is stopping or reopening the microphone for a mute transition.
    pub microphone_mute_pending: bool,
    /// Per-source capture liveness and sustained-silence warnings.
    pub capture_health: CaptureHealthSnapshot,
    pub remote: RemoteAudio,
    pub remote_on_resume: Option<RemoteAudio>,
    pub browser_companion: bool,
    pub browser_received_audio: bool,
    pub persisted_note_revision: Option<u64>,
}

impl Progress {
    fn new(remote: RemoteAudio, browser_companion: bool, microphone_enabled: bool) -> Self {
        Self {
            phase: Phase::Recording,
            elapsed: Duration::ZERO,
            notice: None,
            low_disk_space: false,
            microphone: None,
            microphone_fell_back: false,
            levels: AudioLevels::default(),
            speaker_hint: None,
            native_speaker_problem: None,
            remembered_voices: None,
            live_speakers_enabled: false,
            live_speaker_spans: Arc::default(),
            microphone_muted: !microphone_enabled,
            microphone_included: microphone_enabled,
            microphone_device_muted: false,
            microphone_mute_pending: false,
            capture_health: CaptureHealthSnapshot::default(),
            remote,
            remote_on_resume: None,
            browser_companion,
            browser_received_audio: false,
            persisted_note_revision: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AudioLevels {
    pub microphone: u8,
    pub meeting: Option<u8>,
}

#[derive(Debug)]
pub struct FinishedRecording {
    pub path: PathBuf,
    pub speech_failure: Option<String>,
}

/// A Chrome startup ended before the selected tab delivered audio.
#[derive(Debug)]
pub struct ProvisionalCaptureDiscarded;

impl std::fmt::Display for ProvisionalCaptureDiscarded {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Chrome capture could not start.")
    }
}

impl std::error::Error for ProvisionalCaptureDiscarded {}

enum Control {
    Pause(Option<power::SleepRequest>),
    Resume {
        after_sleep: bool,
    },
    MicrophoneMute {
        muted: bool,
        ack: Sender<io::Result<()>>,
    },
    MeetingAudio {
        source: RemoteAudio,
        ack: remote::Reply,
    },
    BrowserRevoke,
    BrowserTabAudio {
        session_id: String,
        expires_at: Instant,
        ack: remote::Reply,
    },
    Moment(NotebookMoment),
    Notes {
        text: String,
        formatting: Option<sonafolio_notebook::RichNotes>,
        revision: Option<u64>,
    },
    BeginTeamsSlides(StartSlides),
    SaveTeamsSlide(SaveSlide),
    TeamsSpeakerWindow(Option<TeamsWindow>),
    RememberedVoices(Option<VoiceConfig>),
    Stop,
    DiscardProvisional,
    StopForShutdown(mpsc::SyncSender<()>),
}

/// Only published after inputs have closed and the private notes are on disk.
/// Transcription, compression and publication may still be running.
pub struct StagedCapture {
    pub notes: String,
    pub formatting: Option<sonafolio_notebook::RichNotes>,
}

pub struct Recording {
    staged: Arc<OnceLock<StagedCapture>>,
    control: Sender<Control>,
    worker: Option<JoinHandle<io::Result<FinishedRecording>>>,
    state: Arc<Mutex<Progress>>,
    cancelled: Arc<AtomicBool>,
    pairing_code: String,
    pairing_approval: Arc<sonafolio_browser_bridge::PairingApproval>,
    captions: Option<Result<LiveFeed, String>>,
    show_captions: bool,
    retention: AudioRetention,
    corrections: vocabulary::Corrections,
    title: String,
    session_id: String,
    pending_mutes: Arc<AtomicUsize>,
}

struct WorkerState {
    staged: Arc<OnceLock<StagedCapture>>,
    progress: Arc<Mutex<Progress>>,
    cancelled: Arc<AtomicBool>,
    pending_mutes: Arc<AtomicUsize>,
    commands: Sender<Control>,
    pairing_approval: Arc<sonafolio_browser_bridge::PairingApproval>,
}

impl Recording {
    /// Call from a background task. The first successful return means every requested source started.
    pub fn start(options: RecordingOptions) -> io::Result<Self> {
        Self::start_with_retention(options, AudioRetention::Wav)
    }

    pub fn start_with_retention(
        mut options: RecordingOptions,
        retention: AudioRetention,
    ) -> io::Result<Self> {
        validate_recording_sources(
            options.microphone_enabled,
            options.remote.target,
            options.browser_companion,
        )?;
        if let Some(reason) = disk_space::DiskSpaceGuard::start_refusal(&options.library) {
            return Err(io::Error::new(io::ErrorKind::StorageFull, reason));
        }
        let transcript_only = retention == AudioRetention::TranscriptOnly;
        let show_captions = options.live_captions;
        if transcript_only && options.speech.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose a transcription model for a transcript-only recording.",
            ));
        }
        let collections = vocabulary::collections(&options.library, &options.matter_ids);
        let global = vocabulary::local_vocabulary();
        options.matter_ids = collections.iter().map(|matter| matter.id.clone()).collect();
        if let Some(config) = &mut options.speech {
            apply_vocabulary_prompt(config, &global, &collections);
        }
        let corrections = vocabulary::Corrections::with_global(Some(&global), &collections);
        let (control, controls) = mpsc::channel();
        let (ready, readiness) = mpsc::sync_channel::<io::Result<(String, String)>>(1);
        let browser_companion =
            options.browser_companion || options.remote.target == RemoteTarget::Browser;
        let pending_mutes = Arc::new(AtomicUsize::new(0));
        let worker_pending_mutes = Arc::clone(&pending_mutes);
        let state = Arc::new(Mutex::new(Progress::new(
            options.remote.clone(),
            browser_companion,
            options.microphone_enabled,
        )));
        let cancelled = Arc::new(AtomicBool::new(false));
        let input_state = Arc::clone(&state);
        let input_cancellation = Arc::clone(&cancelled);
        let pairing_code = browser::pairing_code();
        let worker_code = pairing_code.clone();
        let pairing_approval = Arc::new(sonafolio_browser_bridge::PairingApproval::default());
        let worker_approval = Arc::clone(&pairing_approval);
        let (live, captions) = if (show_captions || transcript_only)
            && let Some(config) = &options.speech
        {
            let started = if transcript_only {
                LiveCaptions::start_without_audio(config.clone())
            } else {
                LiveCaptions::start(config.clone())
            };
            match started {
                Ok((live, feed)) => (Some(live), Some(Ok(feed))),
                Err(error) if transcript_only => return Err(error),
                Err(error) => (None, Some(Err(error.to_string()))),
            }
        } else {
            (None, None)
        };
        let staged = Arc::new(OnceLock::new());
        let worker_staged = staged.clone();
        let commands = control.clone();
        let worker = thread::Builder::new()
            .name("sonafolio-recorder".into())
            .spawn(move || {
                run(
                    options,
                    retention,
                    controls,
                    ready,
                    worker_code,
                    live,
                    WorkerState {
                        staged: worker_staged,
                        progress: input_state,
                        cancelled: input_cancellation,
                        pending_mutes: worker_pending_mutes,
                        commands,
                        pairing_approval: worker_approval,
                    },
                )
            })?;
        match readiness.recv() {
            Ok(Ok((title, session_id))) => Ok(Self {
                staged,
                control,
                worker: Some(worker),
                state,
                cancelled,
                pairing_code,
                pairing_approval,
                captions,
                show_captions,
                retention,
                corrections,
                title,
                session_id,
                pending_mutes,
            }),
            _ => match worker.join() {
                Ok(Err(error)) => Err(error),
                _ => Err(io::Error::other("Recording thread ended during startup")),
            },
        }
    }

    pub fn progress(&self) -> Progress {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn pairing_code(&self) -> Option<&str> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .browser_companion
            .then_some(self.pairing_code.as_str())
    }

    pub fn chrome_pairing_request(&self) -> Option<sonafolio_browser_bridge::PairingRequest> {
        if self.progress().phase != Phase::Recording {
            return None;
        }
        self.pairing_approval.pending()
    }

    pub fn decide_chrome_pairing(&self, id: &str, approve: bool) {
        if self.progress().phase == Phase::Recording {
            self.pairing_approval.decide(id, approve);
        }
    }

    pub fn audio_retention(&self) -> AudioRetention {
        self.retention
    }

    /// True if part of the transcript cannot be recovered from a retained audio track.
    pub fn transcript_only_is_incomplete(&self) -> bool {
        self.retention == AudioRetention::TranscriptOnly
            && matches!(&self.captions, Some(Ok(feed)) if feed.status() == CaptionStatus::Degraded)
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn revoke_companion_capture(&self) {
        let _ = self.send(Control::BrowserRevoke);
    }

    pub fn approve_companion_capture(&self, url: &str, mode: &str) -> Option<String> {
        (self.progress().phase == Phase::Recording)
            .then(|| {
                self.pairing_approval
                    .approve_companion(self.session_id(), url, mode)
            })
            .flatten()
    }

    pub fn captions(&self) -> Option<CaptionSnapshot> {
        if !self.show_captions {
            return None;
        }
        self.captions.as_ref().map(|feed| match feed {
            Ok(feed) => {
                let mut snapshot = feed.snapshot();
                for caption in &mut snapshot.captions {
                    self.correct_live_caption(caption);
                }
                snapshot
            }
            Err(error) => CaptionSnapshot {
                status: CaptionStatus::Degraded,
                captions: Vec::new(),
                dropped_windows: 0,
                pending_windows: 0,
                last_error: Some(error.clone()),
            },
        })
    }

    pub fn pending_live_caption_windows(&self) -> usize {
        self.captions
            .as_ref()
            .and_then(|feed| feed.as_ref().ok())
            .map_or(0, LiveFeed::pending_windows)
    }

    pub fn live_caption_page(&self, cursor: [usize; 2]) -> (Vec<Caption>, [usize; 2]) {
        let Some(Ok(feed)) = self.captions.as_ref().filter(|_| self.show_captions) else {
            return (Vec::new(), cursor);
        };
        let (mut rows, next) = feed.page(cursor);
        for row in &mut rows {
            self.correct_live_caption(row);
        }
        (rows, next)
    }

    pub fn pause(&self) -> io::Result<()> {
        self.send(Control::Pause(None))
    }
    pub fn resume(&self) -> io::Result<()> {
        self.send(Control::Resume { after_sleep: false })
    }
    pub fn stop(&self) -> io::Result<()> {
        self.send(Control::Stop)
    }

    pub fn discard_provisional_capture(&self) -> io::Result<()> {
        self.send(Control::DiscardProvisional)
    }

    /// Open a new meeting source, or schedule it for Resume while recording is paused.
    pub fn request_meeting_audio(
        &self,
        source: RemoteAudio,
    ) -> io::Result<Receiver<io::Result<RemoteChange>>> {
        if !matches!(self.progress().phase, Phase::Recording | Phase::Paused) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "The recording is being saved.",
            ));
        }
        let (ack, result) = mpsc::channel();
        self.send(Control::MeetingAudio { source, ack })?;
        Ok(result)
    }

    pub fn power_control(&self) -> PowerControl {
        PowerControl {
            commands: self.control.clone(),
            cancelled: Arc::clone(&self.cancelled),
        }
    }

    /// The newest finalized caption by session time, with the current live-captions status.
    pub fn latest_live_caption(&self) -> Option<(CaptionStatus, Option<Caption>)> {
        if !self.show_captions {
            return None;
        }
        match self.captions.as_ref()? {
            Ok(feed) => {
                let (status, mut caption) = feed.latest();
                if let Some(caption) = &mut caption {
                    self.correct_live_caption(caption);
                }
                Some((status, caption))
            }
            Err(_) => Some((CaptionStatus::Degraded, None)),
        }
    }

    fn correct_live_caption(&self, caption: &mut Caption) {
        if let std::borrow::Cow::Owned(corrected) = self.corrections.apply(&caption.text) {
            caption.text = corrected;
        }
    }

    pub fn start_teams_slides(&self, target: TeamsWindow) -> io::Result<TeamsSlides> {
        self.start_presentation_capture(target)
    }

    pub fn start_presentation_capture(&self, target: CaptureWindow) -> io::Result<TeamsSlides> {
        if self.progress().phase != Phase::Recording {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Start or resume recording before choosing a presentation window.",
            ));
        }
        let (handle, start) = StartSlides::prepare(target, self.control.clone());
        self.send(Control::BeginTeamsSlides(start))?;
        Ok(handle)
    }

    pub fn watch_teams_speaker_names(&self, target: Option<TeamsWindow>) -> io::Result<()> {
        if target.is_some() && self.progress().phase != Phase::Recording {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Resume recording before choosing a Teams window.",
            ));
        }
        self.send(Control::TeamsSpeakerWindow(target))
    }

    pub fn label_live_speakers(&self, profile_path: PathBuf) -> io::Result<()> {
        self.send(Control::RememberedVoices(Some(VoiceConfig {
            profile_path,
            speakers: Some(Default::default()),
        })))
    }

    pub fn watch_remembered_voices(&self, profiles: Option<PathBuf>) -> io::Result<()> {
        if profiles.is_some() {
            let progress = self.progress();
            if progress.phase != Phase::Recording || progress.levels.meeting.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Start recording meeting audio before using saved voices.",
                ));
            }
        }
        self.send(Control::RememberedVoices(profiles.map(|profile_path| {
            VoiceConfig {
                profile_path,
                speakers: None,
            }
        })))
    }

    /// Queue a microphone mute transition and return immediately. The receiver resolves only
    /// after the capture worker has stopped/reopened the physical mic and saved its boundary.
    pub fn request_microphone_mute(&self, muted: bool) -> io::Result<Receiver<io::Result<()>>> {
        let mut progress = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !matches!(progress.phase, Phase::Recording | Phase::Paused) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "The recording is being saved.",
            ));
        }
        if !progress.microphone_included && !muted {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The microphone was excluded when this recording started.",
            ));
        }
        let (ack, result) = mpsc::channel();
        self.control
            .send(Control::MicrophoneMute { muted, ack })
            .map_err(|_| {
                io::Error::new(io::ErrorKind::BrokenPipe, "Recording worker has finished")
            })?;
        self.pending_mutes.fetch_add(1, Ordering::Relaxed);
        progress.microphone_mute_pending = true;
        Ok(result)
    }

    /// Synchronous convenience for non-UI callers. UI code should await the receiver from
    /// `request_microphone_mute` on its background executor.
    pub fn set_microphone_muted(&self, muted: bool) -> io::Result<()> {
        self.request_microphone_mute(muted)?
            .recv()
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "Mute transition ended"))?
    }

    /// The session title, available once recording has started.
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn set_private_notes(&self, notes: &str) -> io::Result<()> {
        if notes.encode_utf16().count() > 100_000 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Notes exceed 100,000 UTF-16 code units.",
            ));
        }
        self.send(Control::Notes {
            text: notes.to_owned(),
            formatting: None,
            revision: None,
        })
    }

    pub fn set_private_rich_notes(
        &self,
        notes: &str,
        formatting: &sonafolio_notebook::RichNotes,
    ) -> io::Result<()> {
        self.set_private_rich_notes_with_receipt(notes, formatting, None)
    }

    pub fn set_private_rich_notes_with_receipt(
        &self,
        notes: &str,
        formatting: &sonafolio_notebook::RichNotes,
        revision: Option<u64>,
    ) -> io::Result<()> {
        if notes.encode_utf16().count() > 100_000 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Notes exceed 100,000 UTF-16 code units.",
            ));
        }
        formatting.validate(notes)?;
        self.send(Control::Notes {
            text: notes.to_owned(),
            formatting: Some(formatting.clone()),
            revision,
        })
    }

    pub fn mark_moment(&self, kind: MomentKind, text: &str) -> io::Result<u64> {
        let progress = self.progress();
        if !matches!(progress.phase, Phase::Recording | Phase::Paused) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "The recording is being saved.",
            ));
        }
        let elapsed_ms = progress.elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
        let moment = NotebookMoment::new(elapsed_ms, kind, text)?;
        self.send(Control::Moment(moment))?;
        Ok(elapsed_ms)
    }
    pub fn cancel_transcription(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    fn send(&self, control: Control) -> io::Result<()> {
        self.control
            .send(control)
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "Recording worker has finished"))
    }

    pub fn staged_capture(&self) -> Option<&StagedCapture> {
        self.staged.get()
    }

    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_some_and(JoinHandle::is_finished)
    }

    pub fn finish(mut self) -> io::Result<FinishedRecording> {
        let _ = self.stop();
        self.worker
            .take()
            .expect("recording owns one worker")
            .join()
            .map_err(|_| io::Error::other("Recording thread stopped unexpectedly"))?
    }
}

fn validate_recording_sources(
    microphone_enabled: bool,
    meeting_target: RemoteTarget,
    browser_companion: bool,
) -> io::Result<()> {
    if !microphone_enabled && meeting_target == RemoteTarget::None && !browser_companion {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Meeting-audio-only recording needs a selected meeting audio source or the Chrome companion.",
        ));
    }
    Ok(())
}

impl Drop for Recording {
    fn drop(&mut self) {
        if self.worker.is_some() {
            let _ = self.stop();
            self.cancel_transcription();
        }
    }
}

struct Inputs {
    capture: Capture,
    frames: Receiver<CaptureEvent>,
    offset: Duration,
    microphone: Option<MicrophoneSelection>,
    requested_microphone: Option<String>,
    device_mute: DeviceMuteTracking,
}

#[derive(Default)]
struct DeviceMuteTracking {
    last_known: Option<bool>,
    since: Duration,
}

impl DeviceMuteTracking {
    fn marker(&mut self, muted: Option<bool>) -> Option<&'static str> {
        let muted = muted?;
        match (self.last_known.replace(muted), muted) {
            (None | Some(false), true) => Some("microphone device muted"),
            (Some(true), false) => Some("microphone device unmuted"),
            _ => None,
        }
    }
}

impl Inputs {
    fn start(
        microphone: Option<&str>,
        clock: &Instant,
        microphone_muted: bool,
        microphone_enabled: bool,
    ) -> io::Result<Self> {
        let requested_microphone = microphone.map(str::to_owned);
        let (sender, frames) = mpsc::sync_channel(CAPTURE_EVENT_CAPACITY);
        let (capture, microphone) = if microphone_muted || !microphone_enabled {
            (
                Capture::start_without_microphone(RemoteTarget::None, sender)?,
                None,
            )
        } else {
            let (capture, selection) =
                Capture::start_with_target_and_microphone(RemoteTarget::None, microphone, sender)?;
            (capture, Some(selection))
        };
        let offset = capture.packet_epoch().saturating_duration_since(*clock);
        Ok(Self {
            capture,
            frames,
            offset,
            microphone,
            requested_microphone,
            device_mute: DeviceMuteTracking::default(),
        })
    }

    fn start_microphone(&mut self) -> io::Result<MicrophoneSelection> {
        let selection = self
            .capture
            .start_microphone(self.requested_microphone.as_deref())?;
        self.microphone = Some(selection.clone());
        Ok(selection)
    }

    fn stop_microphone(&mut self) {
        self.capture.stop_microphone();
        self.device_mute = DeviceMuteTracking::default();
    }

    fn restart_microphone(&mut self) -> io::Result<MicrophoneSelection> {
        self.capture.stop_microphone();
        self.microphone = None;
        self.start_microphone()
    }

    fn drain_device_mute(
        &mut self,
        writer: &mut SessionWriter,
        clock: &Instant,
        state: &Mutex<Progress>,
    ) -> bool {
        let mut wrote_marker = false;
        for reading in self
            .capture
            .microphone_device_mute_updates()
            .take(CAPTURE_EVENT_CAPACITY)
        {
            if let Some(text) = self.device_mute.marker(reading.muted) {
                let at = reading.observed_at.saturating_duration_since(*clock);
                writer.marker(at.max(self.device_mute.since), text);
                wrote_marker = true;
            }
            update(state, |progress| {
                progress.microphone_device_muted = reading.muted == Some(true);
            });
        }
        wrote_marker
    }

    fn drain_pending(
        &mut self,
        writer: &mut SessionWriter,
        clock: &Instant,
        state: &Mutex<Progress>,
    ) -> io::Result<()> {
        for event in self.frames.try_iter().take(CAPTURE_EVENT_CAPACITY) {
            handle(event, writer, self.offset, clock.elapsed(), state)?;
        }
        Ok(())
    }

    fn stop(
        self,
        writer: &mut SessionWriter,
        clock: &Instant,
        state: &Mutex<Progress>,
    ) -> io::Result<()> {
        let Self {
            capture,
            frames,
            offset,
            microphone: _,
            requested_microphone: _,
            device_mute: _,
        } = self;
        drop(capture);
        for event in frames.try_iter() {
            handle(event, writer, offset, clock.elapsed(), state)?;
        }
        Ok(())
    }
}

fn run(
    options: RecordingOptions,
    retention: AudioRetention,
    controls: Receiver<Control>,
    ready: mpsc::SyncSender<io::Result<(String, String)>>,
    pairing_code: String,
    live: Option<LiveCaptions>,
    worker: WorkerState,
) -> io::Result<FinishedRecording> {
    let state = worker.progress.as_ref();
    let cancelled = worker.cancelled.as_ref();
    let pending_mutes = worker.pending_mutes.as_ref();
    if let Some(reason) = disk_space::DiskSpaceGuard::start_refusal(&options.library) {
        return Err(io::Error::new(io::ErrorKind::StorageFull, reason));
    }
    let mut writer = SessionWriter::new_with_retention(
        &options.library,
        options.remote.target != RemoteTarget::None,
        options.matter_ids,
        retention,
        options.title,
        options.identity,
    )?;
    writer.calendar_series_id = options.calendar_series_id;
    writer.set_remote(
        options.remote.target,
        options.remote.app.clone(),
        options.remote.automatic_system_fallback,
    );
    writer.live = live;
    if !options.microphone_enabled {
        writer.mute_microphone(Duration::ZERO)?;
        writer.marker(
            Duration::ZERO,
            "Microphone was excluded from this recording.",
        );
    }
    let clock = Instant::now();
    let setup = (|| {
        let meeting = MeetingCapture::start(
            options.remote.clone(),
            options.browser_companion,
            pairing_code,
            &writer,
            clock,
            worker.commands,
            worker.pairing_approval,
        )?;
        let inputs = Inputs::start(
            options.microphone.as_deref(),
            &clock,
            options.provisional_chrome_start,
            options.microphone_enabled,
        )?;
        Ok::<_, io::Error>((Some(inputs), meeting))
    })();
    let (mut capture, mut meeting) = match setup {
        Ok(inputs) => inputs,
        Err(error) => {
            writer.discard();
            return Err(error);
        }
    };
    writer.marker(Duration::ZERO, "Recording started.");
    if options.remote.automatic_system_fallback && options.remote.target == RemoteTarget::System {
        writer.marker(
            Duration::ZERO,
            "Automatic meeting audio selected system audio. Other apps may be audible.",
        );
    }
    if let Some(inputs) = &capture
        && let Some(microphone) = &inputs.microphone
    {
        writer.set_microphone(microphone);
        note_microphone(state, &mut writer, microphone, Duration::ZERO);
    }
    if options.remote.target == RemoteTarget::Browser {
        writer.marker(
            Duration::ZERO,
            "Waiting for audio from the paired Chrome meeting tab.",
        );
    }
    if let Some(inputs) = &mut capture {
        inputs.drain_device_mute(&mut writer, &clock, state);
    }
    checkpoint(&mut writer, clock.elapsed(), state)?;
    let _ = ready.send(Ok((
        writer.title().to_owned(),
        writer.session_id().to_owned(),
    )));
    let mut last_checkpoint = Duration::ZERO;
    let mut last_disk_poll = Duration::ZERO;
    let mut disk_space = disk_space::DiskSpaceGuard::new();
    let mut paused = false;
    let mut sleep_started_at = None;
    let mut resume_retry_at: Option<Instant> = None;
    let mut resume_retry_delay = RESUME_RETRY_INITIAL;
    let mut saved_for_shutdown = None;
    let remote_is_native = meeting.current.is_native();
    let mut health = CaptureHealth::new(
        clock.elapsed().as_millis() as u64,
        options.microphone_enabled
            && !options.provisional_chrome_start
            && !writer.is_microphone_muted(),
        remote_is_native,
        remote_is_native,
    );
    let mut browser_audio_started = false;
    let mut browser_received_audio = false;
    let mut cancel_provisional = false;
    let mut waiting_to_start_microphone = options.provisional_chrome_start;
    let mut teams: Option<Arc<SlideSession>> = None;
    let mut speaker_hints = speaker_hints::Timeline::default();
    let mut native_speaker = speaker_hints::NativeSampler::default();
    let mut voice_profiles: Option<VoiceConfig> = None;
    let mut voice_worker_error = None;
    let outcome = (|| {
        loop {
            let mut ready_change = None;
            let command = if paused {
                if resume_retry_at.is_some_and(|retry_at| Instant::now() >= retry_at) {
                    match controls.try_recv() {
                        Ok(command) => Ok(command),
                        Err(TryRecvError::Empty) => {
                            resume_retry_at = None;
                            Ok(Control::Resume { after_sleep: false })
                        }
                        Err(TryRecvError::Disconnected) => Err(TryRecvError::Disconnected),
                    }
                } else {
                    let timeout = resume_retry_at
                        .map(|retry_at| retry_at.saturating_duration_since(Instant::now()))
                        .unwrap_or(Duration::from_millis(40))
                        .min(Duration::from_millis(40));
                    match controls.recv_timeout(timeout) {
                        Ok(command) => Ok(command),
                        Err(RecvTimeoutError::Disconnected) => Err(TryRecvError::Disconnected),
                        Err(RecvTimeoutError::Timeout) => Err(TryRecvError::Empty),
                    }
                }
            } else {
                controls.try_recv()
            };
            if let Some(inputs) = &mut capture
                && inputs.drain_device_mute(&mut writer, &clock, state)
            {
                checkpoint(&mut writer, clock.elapsed(), state)?;
            }
            match command {
                Ok(Control::Stop) | Err(TryRecvError::Disconnected) => break,
                Ok(Control::StopForShutdown(saved)) => {
                    writer.marker(
                        clock.elapsed(),
                        "System shutdown or sign-out. Saving recording.",
                    );
                    saved_for_shutdown = Some(saved);
                    break;
                }
                Ok(Control::DiscardProvisional) => {
                    if options.provisional_chrome_start
                        && meeting.current.target == RemoteTarget::Browser
                    {
                        if let Some(browser) = &mut meeting.browser {
                            browser.revoke();
                        }
                        cancel_provisional = true;
                    }
                }
                Ok(Control::Notes {
                    text,
                    formatting,
                    revision,
                }) => {
                    writer.notes = text;
                    writer.notes_rich = formatting;
                    if checkpoint(&mut writer, clock.elapsed(), state)?
                        && let Some(revision) = revision
                    {
                        update(state, |progress| {
                            progress.persisted_note_revision = Some(revision)
                        });
                    }
                }
                Ok(Control::Moment(moment)) => {
                    writer.mark_moment(moment);
                    checkpoint(&mut writer, clock.elapsed(), state)?;
                }
                Ok(Control::BeginTeamsSlides(request)) => {
                    if let Some(window) = teams.take() {
                        window.close();
                    }
                    if paused {
                        request.close();
                    } else {
                        teams = Some(request.launch());
                    }
                }
                Ok(Control::SaveTeamsSlide(slide)) => {
                    let result = if !paused
                        && teams
                            .as_ref()
                            .is_some_and(|active| Arc::ptr_eq(active, &slide.shared))
                    {
                        writer.save_teams_slide(
                            &slide,
                            slide.captured_at.saturating_duration_since(clock),
                        )
                    } else {
                        Err(teams_slides::stopped())
                    };
                    let _ = slide.ack.send(result);
                }
                Ok(Control::TeamsSpeakerWindow(target)) if !paused || target.is_none() => {
                    let elapsed = clock.elapsed();
                    speaker_hints
                        .clear_channel(speaker_hints::Channel::Teams, elapsed.as_millis() as u64);
                    native_speaker.select(target, elapsed);
                }
                Ok(Control::RememberedVoices(profiles)) if !paused || profiles.is_none() => {
                    if voice_profiles
                        .as_ref()
                        .is_some_and(|config| config.speakers.is_some())
                    {
                        continue;
                    }
                    voice_profiles = profiles;
                    let enabled = voice_profiles
                        .as_ref()
                        .is_some_and(|config| config.speakers.is_some());
                    update(state, |progress| progress.live_speakers_enabled = enabled);
                    speaker_hints.clear_remembered();
                    voice_worker_error = set_live_voices(&mut writer, voice_profiles.clone());
                }
                Ok(Control::MicrophoneMute { muted, ack }) => {
                    let result = set_local_mute(
                        muted,
                        paused,
                        &mut capture,
                        &mut writer,
                        &clock,
                        state,
                        &mut health,
                    );
                    complete_pending_mute(state, pending_mutes);
                    let _ = ack.send(result);
                }
                Ok(Control::MeetingAudio { source, ack }) => {
                    ready_change = meeting.request(source, paused, clock, state, ack);
                }
                Ok(Control::BrowserRevoke) => {
                    if let Some(browser) = &mut meeting.browser {
                        browser.revoke();
                    }
                }
                Ok(Control::BrowserTabAudio {
                    session_id,
                    expires_at,
                    ack,
                }) => {
                    if paused || session_id != writer.session_id() || Instant::now() >= expires_at {
                        let _ = ack.send(Err(io::Error::other("The paired tab request expired.")));
                    } else {
                        let source = RemoteAudio {
                            target: RemoteTarget::Browser,
                            ..RemoteAudio::default()
                        };
                        ready_change = meeting.request(source, false, clock, state, ack);
                    }
                }
                Ok(Control::Pause(sleep)) if !paused => {
                    meeting.cancel_preparation(
                        "Recording paused before the new meeting source was ready.",
                    );
                    if let Some(window) = teams.take() {
                        window.close();
                    }
                    if let Some(browser) = &mut meeting.browser {
                        browser.set_paused(true);
                        for event in browser.drain(&mut writer, &mut speaker_hints)? {
                            apply_browser_health(event, &mut health);
                        }
                    }
                    if let Some(native) = meeting.native.take() {
                        native.stop(&mut writer, state, clock.elapsed(), false)?;
                    }
                    finish_live_voices(&mut writer, &mut speaker_hints, clock.elapsed(), state);
                    speaker_hints.clear(clock.elapsed().as_millis() as u64);
                    native_speaker.invalidate(clock.elapsed());
                    if let Some(inputs) = capture.take() {
                        inputs.stop(&mut writer, &clock, state)?;
                    }
                    health.disable(CaptureLeg::Microphone, clock.elapsed().as_millis() as u64);
                    health.disable(CaptureLeg::Meeting, clock.elapsed().as_millis() as u64);
                    browser_audio_started = false;
                    if let Some(live) = &mut writer.live {
                        live.flush();
                    }
                    writer.marker(
                        clock.elapsed(),
                        if sleep.is_some() {
                            "Recording paused for system sleep."
                        } else {
                            "Recording paused."
                        },
                    );
                    checkpoint(&mut writer, clock.elapsed(), state)?;
                    paused = true;
                    sleep_started_at = sleep.as_ref().map(|request| request.time);
                    update(state, |progress| {
                        progress.phase = Phase::Paused;
                        progress.microphone_device_muted = false;
                        progress.speaker_hint = None;
                        progress.native_speaker_problem = None;
                        progress.remembered_voices = None;
                    });
                    if let Some(sleep) = sleep {
                        let _ = sleep.saved.send(());
                    }
                }
                Ok(Control::Resume { after_sleep })
                    if paused && (!after_sleep || sleep_started_at.is_some()) =>
                {
                    if let Some(slept_at) = sleep_started_at.take() {
                        writer.marker(
                            clock.elapsed(),
                            power::sleep_gap(slept_at, SystemTime::now()),
                        );
                        checkpoint(&mut writer, clock.elapsed(), state)?;
                    }
                    let resumed = (|| {
                        let native = meeting.open_on_resume(clock)?;
                        let inputs = Inputs::start(
                            options.microphone.as_deref(),
                            &clock,
                            writer.is_microphone_muted(),
                            true,
                        )?;
                        let at = meeting.resume(native, &mut writer, clock, state)?;
                        Ok::<_, io::Error>((inputs, at))
                    })();
                    match resumed {
                        Ok((mut inputs, resumed_at)) => {
                            if let Some(microphone) = &inputs.microphone {
                                note_microphone(state, &mut writer, microphone, clock.elapsed());
                                writer.set_microphone(microphone);
                            }
                            writer.marker(resumed_at, "Recording resumed.");
                            paused = false;
                            resume_retry_at = None;
                            resume_retry_delay = RESUME_RETRY_INITIAL;
                            voice_worker_error =
                                set_live_voices(&mut writer, voice_profiles.clone());
                            let resumed_at_ms = resumed_at.as_millis() as u64;
                            if !writer.is_microphone_muted() {
                                health.enable(CaptureLeg::Microphone, resumed_at_ms);
                            }
                            health.configure_meeting_source(
                                meeting.current.is_native(),
                                resumed_at_ms,
                            );
                            browser_audio_started = false;
                            update(state, |progress| {
                                progress.phase = Phase::Recording;
                                progress.notice = None;
                            });
                            inputs.device_mute.since = resumed_at;
                            inputs.drain_device_mute(&mut writer, &clock, state);
                            capture = Some(inputs);
                            checkpoint(&mut writer, clock.elapsed(), state)?;
                        }
                        Err(error) => {
                            resume_retry_at = Some(Instant::now() + resume_retry_delay);
                            resume_retry_delay = next_resume_retry_delay(resume_retry_delay);
                            update(state, |p| {
                                p.notice = Some(format!(
                                    "Could not resume recording yet. Retrying automatically: {error}"
                                ))
                            });
                        }
                    }
                }
                _ => {}
            }
            if let Some(change) = ready_change.or_else(|| meeting.poll())
                && meeting.apply(change, &mut writer, clock, state, &mut speaker_hints)?
            {
                let at = clock.elapsed();
                health.configure_meeting_source(meeting.current.is_native(), at.as_millis() as u64);
                browser_audio_started = false;
                finish_live_voices(&mut writer, &mut speaker_hints, at, state);
                speaker_hints.clear_remembered();
                voice_worker_error = set_live_voices(&mut writer, voice_profiles.clone());
                update(state, |progress| {
                    progress.capture_health = health.snapshot();
                    if progress
                        .notice
                        .as_deref()
                        .is_some_and(|notice| notice.starts_with("Meeting audio"))
                    {
                        progress.notice = None;
                    }
                });
            }
            if let Some(browser) = &mut meeting.browser {
                for event in browser.drain(&mut writer, &mut speaker_hints)? {
                    if meeting.current.target != RemoteTarget::Browser {
                        continue;
                    }
                    match event {
                        browser::BrowserAudioHealthEvent::Started(at_ms) => {
                            browser_audio_started = true;
                            health.enable(CaptureLeg::Meeting, at_ms);
                        }
                        browser::BrowserAudioHealthEvent::Ended(at_ms) => {
                            browser_audio_started = false;
                            // Keep polling a browser leg after Chrome ends its current audio
                            // stream so the recording UI can report the gap.
                            apply_browser_health(
                                browser::BrowserAudioHealthEvent::Ended(at_ms),
                                &mut health,
                            );
                        }
                        browser::BrowserAudioHealthEvent::Frame { at_ms, peak } => {
                            if !browser_received_audio {
                                browser_received_audio = true;
                                update(state, |progress| progress.browser_received_audio = true);
                            }
                            if !browser_audio_started {
                                browser_audio_started = true;
                                health.enable(CaptureLeg::Meeting, at_ms);
                            }
                            let events = health.on_frame(CaptureLeg::Meeting, at_ms, peak);
                            apply_health_events(
                                events,
                                &mut capture,
                                &mut writer,
                                &clock,
                                state,
                                meeting.native.as_ref(),
                            )?;
                        }
                    }
                }
            }
            if cancel_provisional
                && meeting.current.target == RemoteTarget::Browser
                && !browser_received_audio
                && !writer.has_meeting_media()
            {
                break;
            }
            cancel_provisional = false;
            if waiting_to_start_microphone
                && (browser_received_audio || meeting.current.target != RemoteTarget::Browser)
                && let Some(inputs) = &mut capture
            {
                waiting_to_start_microphone = false;
                if !writer.is_microphone_muted() && !inputs.capture.microphone_is_running() {
                    let at = clock.elapsed();
                    match inputs.start_microphone() {
                        Ok(selection) => {
                            health.enable(CaptureLeg::Microphone, at.as_millis() as u64);
                            writer.set_microphone(&selection);
                            note_microphone(state, &mut writer, &selection, at);
                        }
                        Err(error) => {
                            writer.mute_microphone(at)?;
                            update(state, |progress| {
                                progress.microphone_muted = true;
                                progress.notice =
                                    Some(format!("Could not open the microphone. {error}"));
                            });
                        }
                    }
                }
            }
            if let Some(inputs) = &capture {
                let native = meeting.native.as_ref().and_then(NativeInput::read);
                let microphone =
                    if native.is_some() {
                        match inputs.frames.try_recv() {
                            Ok(event) => Ok(event),
                            Err(TryRecvError::Empty) => Err(RecvTimeoutError::Timeout),
                            Err(TryRecvError::Disconnected) => Err(RecvTimeoutError::Disconnected),
                        }
                    } else {
                        inputs.frames.recv_timeout(Duration::from_millis(
                            if meeting.native.is_some() { 8 } else { 25 },
                        ))
                    };
                let mic_offset = inputs.offset;
                if matches!(microphone, Err(RecvTimeoutError::Disconnected)) {
                    writer.marker(clock.elapsed(), "Capture stopped unexpectedly.");
                    break;
                }
                let ordered = [
                    microphone.ok().map(|event| (event, mic_offset)),
                    native.map(|event| (event, Duration::ZERO)),
                ];
                for (event, offset) in ordered.into_iter().flatten() {
                    match event {
                        CaptureEvent::Packet(packet) => {
                            let leg = match packet.source {
                                AudioSource::Microphone => CaptureLeg::Microphone,
                                AudioSource::System => CaptureLeg::Meeting,
                            };
                            let end = packet.elapsed.saturating_add(samples_duration(
                                packet.samples.len() as u64,
                                packet.sample_rate,
                            ));
                            let at_ms = offset
                                .saturating_add(end)
                                .as_millis()
                                .min(u128::from(u64::MAX))
                                as u64;
                            let peak = packet
                                .samples
                                .iter()
                                .filter(|sample| sample.is_finite())
                                .map(|sample| sample.abs())
                                .fold(0.0_f32, f32::max);
                            let has_samples = !packet.samples.is_empty();
                            writer.append(packet, offset)?;
                            if has_samples {
                                let events = health.on_frame(leg, at_ms, peak);
                                apply_health_events(
                                    events,
                                    &mut capture,
                                    &mut writer,
                                    &clock,
                                    state,
                                    meeting.native.as_ref(),
                                )?;
                            }
                        }
                        fault @ CaptureEvent::Fault { .. } => {
                            handle(fault, &mut writer, offset, clock.elapsed(), state)?;
                        }
                    }
                }
            }
            let elapsed = clock.elapsed();
            if !paused {
                let events = health.poll(elapsed.as_millis().min(u128::from(u64::MAX)) as u64);
                apply_health_events(
                    events,
                    &mut capture,
                    &mut writer,
                    &clock,
                    state,
                    meeting.native.as_ref(),
                )?;
            }
            if !paused && elapsed.saturating_sub(last_disk_poll) >= disk_space::POLL_INTERVAL {
                last_disk_poll = elapsed;
                let free_bytes = disk_space::available_bytes(&options.library).ok();
                match disk_space.on_poll(free_bytes) {
                    disk_space::DiskSpaceAction::Stop => {
                        writer.marker(elapsed, disk_space::STOPPED_FOR_LOW_DISK_MARKER);
                        update(state, |progress| {
                            progress.low_disk_space = true;
                            progress.notice =
                                Some(disk_space::STOPPED_FOR_LOW_DISK_NOTICE.to_owned());
                        });
                        break;
                    }
                    disk_space::DiskSpaceAction::Warn => {
                        writer.marker(elapsed, disk_space::LOW_DISK_SPACE_MARKER);
                        update(state, |progress| {
                            progress.low_disk_space = true;
                            progress.notice = Some(
                            "Disk space is getting low. Sonafolio will stop and save the recording before the drive fills."
                                .to_owned(),
                        );
                        });
                        checkpoint(&mut writer, elapsed, state)?;
                    }
                    disk_space::DiskSpaceAction::None => {}
                }
            }
            let levels = writer.audio_levels(elapsed);
            if !paused {
                native_speaker.poll(elapsed, &mut speaker_hints);
                if let Some(voice) = &mut writer.live_voice {
                    drain_live_voices(voice, &mut speaker_hints, elapsed, state);
                }
            }
            speaker_hints.expire(elapsed.as_millis() as u64);
            update(state, |progress| {
                progress.elapsed = elapsed;
                progress.levels = levels;
                progress.capture_health = health.snapshot();
                let current = speaker_hints.current();
                if progress.speaker_hint.as_deref() != current {
                    progress.speaker_hint = current.map(str::to_owned);
                }
                progress.native_speaker_problem = native_speaker.problem;
                progress.remembered_voices = writer
                    .live_voice
                    .as_ref()
                    .map(|voice| voice.status)
                    .or(voice_worker_error);
            });
            if elapsed.saturating_sub(last_checkpoint) >= Duration::from_secs(2) {
                checkpoint(&mut writer, elapsed, state)?;
                last_checkpoint = elapsed;
            }
        }
        if let Some(window) = teams.take() {
            window.close();
        }
        meeting.cancel_preparation("Recording ended before the new meeting source was ready.");
        if let Some(mut browser) = meeting.browser.take() {
            browser.set_paused(true);
            let _ = browser.drain(&mut writer, &mut speaker_hints)?;
        }
        if let Some(native) = meeting.native.take() {
            native.stop(&mut writer, state, clock.elapsed(), false)?;
        }
        if let Some(inputs) = capture.take() {
            inputs.stop(&mut writer, &clock, state)?;
        }
        Ok::<(), io::Error>(())
    })();
    if let Some(window) = teams.take() {
        window.close();
    }
    if outcome.is_ok()
        && cancel_provisional
        && !browser_received_audio
        && !writer.has_meeting_content()
    {
        fail_pending_requests(&controls, state, pending_mutes);
        writer.discard();
        return Err(io::Error::other(ProvisionalCaptureDiscarded));
    }
    let elapsed = clock.elapsed();
    finish_live_voices(&mut writer, &mut speaker_hints, elapsed, state);
    speaker_hints.clear(elapsed.as_millis() as u64);
    if let Err(error) = speaker_hints.save(&writer.stage) {
        update(state, |progress| {
            progress.notice = Some(format!("Could not save the speaker cues. {error}"))
        });
    }
    update(state, |progress| {
        progress.phase = Phase::Finalizing;
        progress.elapsed = elapsed;
        progress.microphone_device_muted = false;
        progress.speaker_hint = None;
        progress.native_speaker_problem = None;
        progress.remembered_voices = None;
    });
    fail_pending_requests(&controls, state, pending_mutes);
    if let Err(error) = outcome {
        return Err(io::Error::new(
            error.kind(),
            format!(
                "Recording stopped. Audio recovery folder: {}. {error}",
                writer.stage.display()
            ),
        ));
    }
    let result = writer.finish_with_progress(
        elapsed,
        options.speech.as_ref(),
        cancelled,
        |notes, formatting| {
            let _ = worker.staged.set(StagedCapture {
                notes: notes.to_owned(),
                formatting: formatting.cloned(),
            });
        },
        || update(state, |progress| progress.phase = Phase::Transcribing),
        || update(state, |progress| progress.phase = Phase::Finalizing),
    );
    if let Some(saved) = saved_for_shutdown {
        let _ = saved.send(());
    }
    result
}

fn set_live_voices(
    writer: &mut SessionWriter,
    profiles: Option<VoiceConfig>,
) -> Option<RememberedVoiceStatus> {
    writer.live_voice = None;
    if let Some(profiles) = profiles {
        match live_voice::LiveVoiceSuggestions::start(profiles) {
            Ok(voice) => writer.live_voice = Some(voice),
            Err(_) => return Some(RememberedVoiceStatus::Unavailable),
        }
    }
    None
}

fn drain_live_voices(
    voice: &mut live_voice::LiveVoiceSuggestions,
    speaker_hints: &mut speaker_hints::Timeline,
    elapsed: Duration,
    state: &Mutex<Progress>,
) {
    voice.drain(|event| match event {
        VoiceUpdate::Hint(hint) => {
            speaker_hints.observe_remembered(hint, elapsed.as_millis() as u64)
        }
        VoiceUpdate::Speaker(span) => update(state, |progress| {
            let spans = Arc::make_mut(&mut progress.live_speaker_spans);
            if spans.last().is_none_or(|last| last.end_ms <= span.start_ms) {
                if spans.len() == 4096 {
                    spans.drain(..32);
                }
                spans.push(span);
            }
        }),
        VoiceUpdate::Status(_) => {}
    });
}

fn finish_live_voices(
    writer: &mut SessionWriter,
    speaker_hints: &mut speaker_hints::Timeline,
    now: Duration,
    state: &Mutex<Progress>,
) {
    if let Some(mut voice) = writer.live_voice.take() {
        drain_live_voices(&mut voice, speaker_hints, now, state);
    }
}

fn checkpoint(
    writer: &mut SessionWriter,
    elapsed: Duration,
    state: &Mutex<Progress>,
) -> io::Result<bool> {
    if let Some(error) = writer.checkpoint(elapsed)? {
        update(state, |progress| {
            progress.notice = Some(format!(
                "Could not save the recording recovery information. {error}"
            ))
        });
        return Ok(false);
    }
    Ok(true)
}

fn set_local_mute(
    desired: bool,
    paused: bool,
    capture: &mut Option<Inputs>,
    writer: &mut SessionWriter,
    clock: &Instant,
    state: &Mutex<Progress>,
    health: &mut CaptureHealth,
) -> io::Result<()> {
    if writer.is_microphone_muted() == desired {
        return Ok(());
    }
    let mut failure = None;
    if desired {
        health.disable(CaptureLeg::Microphone, clock.elapsed().as_millis() as u64);
        if !paused && let Some(inputs) = capture.as_mut() {
            inputs.stop_microphone();
        }
        // A dropped stream cannot deliver new frames. Acknowledge that privacy boundary before
        // draining queued data so even an unrelated write failure cannot report the mic live.
        update(state, |progress| {
            progress.microphone_muted = true;
            progress.microphone_device_muted = false;
            progress.levels.microphone = 0;
        });
        if !paused
            && let Some(inputs) = capture.as_mut()
            && let Err(error) = inputs.drain_pending(writer, clock, state)
        {
            failure = Some(error);
        }
        let at = clock.elapsed();
        if let Some(live) = &mut writer.live {
            live.flush_source(CaptionSource::Microphone);
        }
        if let Err(error) = writer.mute_microphone(at) {
            failure.get_or_insert(error);
        }
        writer.marker(at, "microphone muted by user");
    } else {
        // Reopening is fallible. Keep both the persisted and visible state muted until a fresh
        // device has resolved, built, and started successfully.
        let selection = if paused {
            None
        } else {
            let inputs = capture.as_mut().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Microphone capture is not active.",
                )
            })?;
            Some(inputs.start_microphone()?)
        };
        update(state, |progress| progress.microphone_muted = false);
        let at = clock.elapsed();
        if !paused {
            health.enable(CaptureLeg::Microphone, at.as_millis() as u64);
        }
        if let Some(selection) = &selection {
            writer.set_microphone(selection);
            note_microphone(state, writer, selection, at);
        }
        if let Some(live) = &mut writer.live {
            live.flush_source(CaptionSource::Microphone);
        }
        if let Err(error) = writer.unmute_microphone(at) {
            failure = Some(error);
        }
        writer.marker(at, "microphone unmuted");
        if let Some(inputs) = capture.as_mut() {
            inputs.device_mute.since = at;
            inputs.drain_device_mute(writer, clock, state);
        }
    }
    if let Err(error) = checkpoint(writer, clock.elapsed(), state) {
        failure.get_or_insert(error);
    }
    failure.map_or(Ok(()), Err)
}

fn fail_pending_requests(
    controls: &Receiver<Control>,
    state: &Mutex<Progress>,
    pending: &AtomicUsize,
) {
    for control in controls.try_iter() {
        match control {
            Control::MicrophoneMute { ack, .. } => {
                let _ = ack.send(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "Recording ended before the microphone mute transition completed.",
                )));
            }
            Control::MeetingAudio { ack, .. } | Control::BrowserTabAudio { ack, .. } => {
                let _ = ack.send(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "Recording ended before meeting audio could change.",
                )));
            }
            Control::BeginTeamsSlides(start) => start.close(),
            Control::SaveTeamsSlide(slide) => {
                let _ = slide.ack.send(Err(teams_slides::stopped()));
            }
            _ => {}
        }
    }
    let mut progress = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    pending.store(0, Ordering::Relaxed);
    progress.microphone_mute_pending = false;
}

fn complete_pending_mute(state: &Mutex<Progress>, pending: &AtomicUsize) {
    let mut progress = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    progress.microphone_mute_pending = pending.fetch_sub(1, Ordering::Relaxed) > 1;
}

fn apply_browser_health(event: browser::BrowserAudioHealthEvent, health: &mut CaptureHealth) {
    match event {
        browser::BrowserAudioHealthEvent::Started(at_ms) => {
            health.enable(CaptureLeg::Meeting, at_ms);
        }
        browser::BrowserAudioHealthEvent::Ended(_) => {
            // AudioEnded marks a gap in the browser stream. The watchdog remains enabled until
            // fresh AudioStarted or an explicit pause/source change resets the leg.
        }
        browser::BrowserAudioHealthEvent::Frame { at_ms, peak } => {
            health.on_frame(CaptureLeg::Meeting, at_ms, peak);
        }
    }
}

fn next_resume_retry_delay(current: Duration) -> Duration {
    current.saturating_mul(2).min(RESUME_RETRY_MAX)
}

fn apply_health_events(
    events: Vec<HealthEvent>,
    capture: &mut Option<Inputs>,
    writer: &mut SessionWriter,
    clock: &Instant,
    state: &Mutex<Progress>,
    remote: Option<&NativeInput>,
) -> io::Result<()> {
    for event in events {
        match event {
            HealthEvent::Stalled {
                leg,
                restart,
                terminal,
                attempt,
            } => {
                let at = clock.elapsed();
                let label = match leg {
                    CaptureLeg::Microphone => "microphone",
                    CaptureLeg::Meeting => "meeting audio",
                };
                if attempt <= 1 || terminal {
                    writer.marker(
                        at,
                        format!("{label} capture stopped; checking the selected source"),
                    );
                }
                if terminal {
                    let notice = match leg {
                        CaptureLeg::Microphone => {
                            "Microphone capture could not be restarted. The rest of this recording has no microphone audio."
                        }
                        CaptureLeg::Meeting => {
                            "Meeting audio capture could not be restarted. The rest of this recording has no meeting audio."
                        }
                    };
                    writer.marker(at, notice);
                    update(state, |progress| progress.notice = Some(notice.to_owned()));
                } else if restart {
                    let result = match leg {
                        CaptureLeg::Microphone => {
                            let Some(inputs) = capture.as_mut() else {
                                continue;
                            };
                            inputs.restart_microphone().map(|selection| {
                                note_microphone(state, writer, &selection, at);
                                writer.set_microphone(&selection);
                            })
                        }
                        CaptureLeg::Meeting => remote.map_or_else(
                            || {
                                Err(io::Error::new(
                                    io::ErrorKind::NotConnected,
                                    "There is no native meeting audio source.",
                                ))
                            },
                            NativeInput::restart,
                        ),
                    };
                    match result {
                        Ok(()) => {
                            let text = match leg {
                                CaptureLeg::Microphone => {
                                    "Microphone capture restarted; waiting for audio."
                                }
                                CaptureLeg::Meeting => {
                                    "Meeting audio capture restarted; waiting for audio."
                                }
                            };
                            update(state, |progress| progress.notice = Some(text.to_owned()));
                        }
                        Err(error) => {
                            update(state, |progress| {
                                progress.notice =
                                    Some(format!("Could not restart {label} capture: {error}"));
                            });
                        }
                    }
                }
            }
            HealthEvent::Recovered(leg) => {
                let at = clock.elapsed();
                let text = match leg {
                    CaptureLeg::Microphone => "Microphone audio resumed.",
                    CaptureLeg::Meeting => "Meeting audio resumed.",
                };
                writer.marker(at, text);
                update(state, |progress| {
                    if progress.notice.as_deref().is_some_and(|notice| {
                        notice.contains("waiting for audio") || notice.contains("Could not restart")
                    }) {
                        progress.notice = None;
                    }
                });
            }
            HealthEvent::Silent(_) | HealthEvent::SoundResumed(_) => {}
        }
    }
    Ok(())
}

fn samples_duration(samples: u64, sample_rate: u32) -> Duration {
    if sample_rate == 0 {
        return Duration::ZERO;
    }
    Duration::from_secs(samples / u64::from(sample_rate))
        + Duration::from_nanos(
            samples % u64::from(sample_rate) * 1_000_000_000 / u64::from(sample_rate),
        )
}

fn handle(
    event: CaptureEvent,
    writer: &mut SessionWriter,
    offset: Duration,
    elapsed: Duration,
    state: &Mutex<Progress>,
) -> io::Result<()> {
    match event {
        CaptureEvent::Packet(packet) => writer.append(packet, offset),
        CaptureEvent::Fault {
            source: AudioSource::Microphone,
            ..
        } if writer.is_microphone_muted() => Ok(()),
        CaptureEvent::Fault { source, message } => {
            let label = match source {
                AudioSource::Microphone => "Microphone",
                AudioSource::System => "Meeting audio",
            };
            let notice = format!("{label}: {message}");
            update(state, |progress| {
                if progress.notice.as_deref() != Some(notice.as_str()) {
                    writer.marker(elapsed, notice.clone());
                    progress.notice = Some(notice);
                }
            });
            Ok(())
        }
    }
}

fn update(state: &Mutex<Progress>, f: impl FnOnce(&mut Progress)) {
    f(&mut state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()));
}

fn note_microphone(
    state: &Mutex<Progress>,
    writer: &mut SessionWriter,
    selection: &MicrophoneSelection,
    at: Duration,
) {
    let name = &selection.actual.name;
    update(state, |progress| {
        if selection.fell_back_to_default {
            writer.marker(
                at,
                format!(
                    "Selected microphone is unavailable. Using the default microphone ({name})."
                ),
            );
        } else if progress
            .microphone
            .as_ref()
            .is_some_and(|previous| previous != name)
        {
            writer.marker(at, format!("Microphone changed to {name}."));
        }
        progress.microphone = Some(name.clone());
        progress.microphone_fell_back = selection.fell_back_to_default;
        progress.microphone_device_muted = false;
    });
}

pub fn supports_system_audio() -> bool {
    Capture::supports_system_audio()
}

fn record_backend(combined: &mut String, observed: &str) {
    // All-zero tracks skip inference and have no device observation.
    if observed.is_empty() {
        return;
    }
    if combined.is_empty() {
        combined.push_str(observed);
    } else if combined != observed && combined != "mixed" {
        "mixed".clone_into(combined);
    }
}

#[test]
fn silent_tracks_do_not_change_the_observed_backend() {
    let mut backend = String::new();
    record_backend(&mut backend, "");
    assert!(backend.is_empty());
    record_backend(&mut backend, "metal");
    record_backend(&mut backend, "");
    assert_eq!(backend, "metal");
    record_backend(&mut backend, "cpu");
    assert_eq!(backend, "mixed");
}

fn apply_vocabulary_prompt(
    config: &mut Configuration,
    global: &matters::MatterVocabulary,
    collections: &[matters::Matter],
) {
    if config.runtime.supports_vocabulary_prompt() && config.prompt.is_none() {
        let prompt = matters::build_initial_prompt(Some(global), collections);
        if !prompt.is_empty() {
            config.prompt = Some(prompt);
        }
    }
}

#[cfg(test)]
mod mute_boundary_tests {
    use super::*;
    use hound::WavReader;
    use serde_json::Value;
    use std::{fs, sync::atomic::AtomicBool};

    #[test]
    fn resume_retry_delay_grows_to_ten_seconds_and_stays_capped() {
        let mut delay = RESUME_RETRY_INITIAL;
        assert_eq!(delay, Duration::from_millis(250));
        for expected in [500, 1_000, 2_000, 4_000, 8_000, 10_000, 10_000] {
            delay = next_resume_retry_delay(delay);
            assert_eq!(delay, Duration::from_millis(expected));
        }
    }

    #[test]
    fn browser_audio_end_keeps_watchdog_active_until_audio_resumes() {
        let mut health = CaptureHealth::new(0, false, false, false);
        apply_browser_health(browser::BrowserAudioHealthEvent::Started(100), &mut health);
        apply_browser_health(
            browser::BrowserAudioHealthEvent::Frame {
                at_ms: 200,
                peak: 0.1,
            },
            &mut health,
        );
        apply_browser_health(browser::BrowserAudioHealthEvent::Ended(250), &mut health);

        assert_eq!(
            health.poll(8_201),
            [HealthEvent::Stalled {
                leg: CaptureLeg::Meeting,
                restart: false,
                terminal: false,
                attempt: 0,
            }]
        );
        assert!(health.snapshot().meeting_stalled);

        apply_browser_health(
            browser::BrowserAudioHealthEvent::Started(8_300),
            &mut health,
        );
        assert!(!health.snapshot().meeting_stalled);
        assert!(health.poll(8_300 + 8_000).is_empty());
    }

    #[test]
    fn meeting_only_requires_an_explicit_meeting_source() {
        assert_eq!(
            validate_recording_sources(false, RemoteTarget::None, false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        for target in [
            RemoteTarget::System,
            RemoteTarget::Process(42),
            RemoteTarget::Browser,
        ] {
            assert!(validate_recording_sources(false, target, false).is_ok());
        }
        assert!(validate_recording_sources(false, RemoteTarget::None, true).is_ok());
        assert!(validate_recording_sources(true, RemoteTarget::None, false).is_ok());
    }

    #[test]
    fn disabled_microphone_ignores_a_stale_device_selection() {
        let clock = Instant::now();
        let inputs = Inputs::start(Some("missing-device-id"), &clock, false, false).unwrap();
        assert!(inputs.microphone.is_none());
    }

    #[test]
    fn device_mute_markers_require_a_known_device_state() {
        let mut device = DeviceMuteTracking::default();
        assert_eq!(device.marker(None), None);
        assert_eq!(device.marker(Some(false)), None);
        assert_eq!(device.marker(Some(true)), Some("microphone device muted"));
        assert_eq!(device.marker(Some(true)), None);
        assert_eq!(device.marker(None), None);
        assert_eq!(device.marker(Some(true)), None);
        assert_eq!(
            device.marker(Some(false)),
            Some("microphone device unmuted")
        );
        assert_eq!(device.marker(Some(false)), None);
    }

    #[test]
    fn each_open_microphone_reports_an_initial_mute_without_a_spurious_unmute() {
        let mut initially_muted = DeviceMuteTracking::default();
        assert_eq!(
            initially_muted.marker(Some(true)),
            Some("microphone device muted")
        );
        let mut resumed_live = DeviceMuteTracking::default();
        assert_eq!(resumed_live.marker(Some(false)), None);
        let mut reopened_muted = DeviceMuteTracking::default();
        assert_eq!(
            reopened_muted.marker(Some(true)),
            Some("microphone device muted")
        );
    }

    #[test]
    fn pending_mute_receives_a_terminal_reply_and_later_requests_are_rejected() {
        let (control, controls) = mpsc::channel();
        let recording = Recording {
            staged: Default::default(),
            control,
            worker: None,
            state: Arc::new(Mutex::new(Progress {
                phase: Phase::Recording,
                elapsed: Duration::ZERO,
                notice: None,
                low_disk_space: false,
                microphone: None,
                microphone_fell_back: false,
                levels: AudioLevels::default(),
                speaker_hint: None,
                native_speaker_problem: None,
                remembered_voices: None,
                live_speakers_enabled: false,
                live_speaker_spans: Arc::default(),
                microphone_muted: false,
                microphone_included: true,
                microphone_device_muted: false,
                microphone_mute_pending: false,
                capture_health: CaptureHealthSnapshot::default(),
                remote: RemoteAudio::default(),
                remote_on_resume: None,
                browser_companion: false,
                browser_received_audio: false,
                persisted_note_revision: None,
            })),
            cancelled: Arc::new(AtomicBool::new(false)),
            pairing_code: String::new(),
            pairing_approval: Arc::default(),
            captions: None,
            show_captions: false,
            retention: AudioRetention::Wav,
            corrections: vocabulary::Corrections::default(),
            title: String::new(),
            session_id: String::new(),
            pending_mutes: Arc::new(AtomicUsize::new(0)),
        };
        let reply = recording.request_microphone_mute(true).unwrap();
        assert!(recording.progress().microphone_mute_pending);
        update(&recording.state, |progress| {
            progress.phase = Phase::Finalizing
        });
        fail_pending_requests(&controls, &recording.state, &recording.pending_mutes);
        assert_eq!(
            reply.recv().unwrap().unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(
            recording.request_microphone_mute(false).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(!recording.progress().microphone_mute_pending);
    }

    #[test]
    fn late_microphone_callback_is_discarded_after_mute_but_remote_audio_continues() {
        let library = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(library.path(), true, Vec::new()).unwrap();
        writer.mute_microphone(Duration::ZERO).unwrap();
        let state = Mutex::new(Progress {
            phase: Phase::Recording,
            elapsed: Duration::ZERO,
            notice: None,
            low_disk_space: false,
            microphone: None,
            microphone_fell_back: false,
            levels: AudioLevels::default(),
            speaker_hint: None,
            native_speaker_problem: None,
            remembered_voices: None,
            live_speakers_enabled: false,
            live_speaker_spans: Arc::default(),
            microphone_muted: true,
            microphone_included: true,
            microphone_device_muted: false,
            microphone_mute_pending: false,
            capture_health: CaptureHealthSnapshot::default(),
            remote: RemoteAudio::default(),
            remote_on_resume: None,
            browser_companion: false,
            browser_received_audio: false,
            persisted_note_revision: None,
        });
        let packet = |source| {
            CaptureEvent::Packet(sonafolio_capture::CapturePacket {
                source,
                elapsed: Duration::ZERO,
                sample_rate: 16_000,
                samples: vec![0.4; 1_600],
            })
        };

        handle(
            packet(AudioSource::Microphone),
            &mut writer,
            Duration::ZERO,
            Duration::ZERO,
            &state,
        )
        .unwrap();
        handle(
            packet(AudioSource::System),
            &mut writer,
            Duration::ZERO,
            Duration::ZERO,
            &state,
        )
        .unwrap();
        let saved = writer
            .finish(
                Duration::from_millis(100),
                None,
                &AtomicBool::new(false),
                || {},
            )
            .unwrap();
        let samples = |name| {
            WavReader::open(saved.path.join(name))
                .unwrap()
                .samples::<i16>()
                .map(Result::unwrap)
                .collect::<Vec<_>>()
        };
        assert!(samples("local.wav").iter().all(|sample| *sample == 0));
        assert!(samples("remote.wav").iter().any(|sample| *sample != 0));
        let manifest: Value =
            serde_json::from_slice(&fs::read(saved.path.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["files"][0]["name"], "local.wav");
    }
}
