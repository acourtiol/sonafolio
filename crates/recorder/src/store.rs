use crate::{
    AudioRetention, ImportDate, LocalIdentity,
    flac::encode_wav,
    live::{CaptionSource, CaptionTrack, LiveCaptions},
    teams_slides::{self, SaveSlide},
};
use hound::{SampleFormat, WavSpec, WavWriter};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sonafolio_capture::{AudioSource, CapturePacket, MicrophoneSelection, RemoteTarget};
use sonafolio_notebook::{NotebookMoment, RichNotes};
use sonafolio_speech::{Configuration, Transcriber};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime},
};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[cfg(test)]
mod endurance;
mod recovery;
use recovery::{CheckpointWriter, StageLease, discard_checkpoint, local_library};
pub use recovery::{RecoveryIssue, RecoveryReport, recover_library};

pub(crate) const SAMPLE_RATE: u32 = 16_000;
const TRACK_FILES: [(&str, &str); 2] = [("local.wav", "local.flac"), ("remote.wav", "remote.flac")];

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SilenceSpan {
    start_sample: u64,
    end_sample: u64,
    reason: SilenceReason,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum SilenceReason {
    ClockGap,
    EndPad,
    MicrophoneMute,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct MicrophoneMuteSpan {
    start_sample: u64,
    end_sample: u64,
}

/// One running resampler per input so a fractional sample isn't lost on every callback.
#[derive(Default)]
struct Resampler {
    input_rate: u32,
    phase: u64,
    sum: f32,
    count: u32,
}

impl Resampler {
    fn set_rate(&mut self, rate: u32) {
        if self.input_rate != rate {
            *self = Self {
                input_rate: rate,
                ..Self::default()
            };
        }
    }

    fn write_sample(
        &mut self,
        sample: f32,
        mut write: impl FnMut(i16) -> io::Result<()>,
    ) -> io::Result<()> {
        let sample = if sample.is_finite() {
            sample.clamp(-1., 1.)
        } else {
            0.
        };
        self.sum += sample;
        self.count += 1;
        self.phase += u64::from(SAMPLE_RATE);
        if self.phase >= u64::from(self.input_rate) {
            // Average the contributing samples when decimating high-rate device audio.
            let pcm = (self.sum / self.count as f32 * f32::from(i16::MAX)).round() as i16;
            while self.phase >= u64::from(self.input_rate) {
                write(pcm)?;
                self.phase -= u64::from(self.input_rate);
            }
            self.sum = 0.;
            self.count = 0;
        }
        Ok(())
    }
}

/// Bounded, volatile audio for the explicit setup check. Each source uses the
/// same resampling and live decoding path as a recording.
#[derive(Default)]
pub struct AudioCheck {
    resampler: Resampler,
    pcm: Vec<i16>,
}

impl AudioCheck {
    pub fn push(&mut self, rate: u32, samples: &[f32]) {
        if !(8000..=384000).contains(&rate) {
            return;
        }
        self.resampler.set_rate(rate);
        const LIMIT: usize = SAMPLE_RATE as usize * 10;
        for &sample in samples {
            if self.pcm.len() >= LIMIT {
                break;
            }
            let _ = self.resampler.write_sample(sample, |pcm| {
                if self.pcm.len() < LIMIT {
                    self.pcm.push(pcm);
                }
                Ok(())
            });
        }
    }

    pub fn preview(
        self,
        transcriber: &mut Transcriber<'_>,
        cancelled: &AtomicBool,
    ) -> io::Result<String> {
        if self.pcm.iter().all(|sample| *sample == 0) {
            return Ok(String::new());
        }
        let window = super::live::Window {
            source: super::live::CaptionSource::Microphone,
            start_sample: 0,
            emit_after_sample: 0,
            samples: self.pcm,
        };
        let transcript = super::live::transcribe_window(transcriber, &window, cancelled, true)?;
        Ok(transcript
            .segments
            .iter()
            .map(|s| s.text.trim())
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(500)
            .collect())
    }
}

#[cfg(test)]
#[test]
fn setup_preview_caps_each_source_and_rejects_an_invalid_rate() {
    let mut check = AudioCheck::default();
    check.push(0, &[1.0; 20]);
    assert!(check.pcm.is_empty());
    check.push(48000, &vec![0.5; 48000 * 11]);
    assert_eq!(check.pcm.len(), 160000);
    assert_eq!(check.pcm[0], 16384);
}

struct Track {
    filename: &'static str,
    writer: Option<WavWriter<BufWriter<File>>>,
    samples: u64,
    captured: bool,
    resampler: Resampler,
    fabricated: Vec<SilenceSpan>,
    peak: u16,
    peak_at: Duration,
}

impl Track {
    fn new(audio_dir: Option<&Path>, filename: &'static str) -> io::Result<Self> {
        let writer = audio_dir
            .map(|dir| {
                WavWriter::create(
                    dir.join(filename),
                    WavSpec {
                        channels: 1,
                        sample_rate: SAMPLE_RATE,
                        bits_per_sample: 16,
                        sample_format: SampleFormat::Int,
                    },
                )
                .map_err(wav_error)
            })
            .transpose()?;
        Ok(Self {
            filename,
            writer,
            samples: 0,
            captured: false,
            resampler: Resampler::default(),
            fabricated: Vec::new(),
            peak: 0,
            peak_at: Duration::ZERO,
        })
    }

    fn append(
        &mut self,
        packet: &CapturePacket,
        at: Duration,
        collect_pcm: bool,
    ) -> io::Result<Option<(u64, Vec<i16>)>> {
        if !(8_000..=384_000).contains(&packet.sample_rate)
            || packet.samples.len() > packet.sample_rate as usize * 5
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid audio capture packet",
            ));
        }
        let sample_index = samples_at(at);
        if sample_index.saturating_sub(self.samples) > u64::from(SAMPLE_RATE / 100) {
            self.pad(sample_index, SilenceReason::ClockGap)?;
            self.resampler = Resampler::default();
        }
        self.resampler.set_rate(packet.sample_rate);
        self.captured |= !packet.samples.is_empty();
        let start_sample = self.samples;
        let mut collected_pcm = collect_pcm.then(Vec::new);
        let mut peak = 0;
        for sample in &packet.samples {
            self.resampler.write_sample(*sample, |value| {
                if let Some(writer) = &mut self.writer {
                    writer.write_sample(value).map_err(wav_error)?;
                }
                self.samples += 1;
                peak = peak.max(value.unsigned_abs());
                if let Some(pcm) = &mut collected_pcm {
                    pcm.push(value);
                }
                Ok(())
            })?;
        }
        if peak >= self.peak || at.saturating_sub(self.peak_at) >= Duration::from_millis(220) {
            self.peak = peak;
            self.peak_at = at;
        }
        Ok(collected_pcm.map(|pcm| (start_sample, pcm)))
    }

    fn level(&self, elapsed: Duration) -> u8 {
        if self.peak == 0 || elapsed.saturating_sub(self.peak_at) >= Duration::from_millis(450) {
            return 0;
        }
        let db = 20.0 * (f32::from(self.peak) / 32768.0).log10();
        ((db + 60.0) * (100.0 / 60.0)).round().clamp(0.0, 100.0) as u8
    }

    fn pad(&mut self, end: u64, reason: SilenceReason) -> io::Result<()> {
        if end > self.samples {
            let Some(writer) = &mut self.writer else {
                self.samples = end;
                return Ok(());
            };
            let start = self.samples;
            while self.samples < end {
                let count = (end - self.samples).min(32_768) as u32;
                let mut silence = writer.get_i16_writer(count);
                for _ in 0..count {
                    silence.write_sample(0);
                }
                silence.flush().map_err(wav_error)?;
                self.samples += u64::from(count);
            }
            if let Some(previous) = self.fabricated.last_mut()
                && previous.reason == reason
                && previous.end_sample == start
            {
                previous.end_sample = end;
            } else {
                self.fabricated.push(SilenceSpan {
                    start_sample: start,
                    end_sample: end,
                    reason,
                });
            }
        }
        Ok(())
    }
}

pub(crate) struct SessionWriter {
    pub(crate) calendar_series_id: Option<String>,
    destination: PathBuf,
    pub(crate) stage: PathBuf,
    checkpoint: CheckpointWriter,
    id: String,
    title: String,
    started: OffsetDateTime,
    clock: SessionClock,
    remote_mode: &'static str,
    remote_app: Option<String>,
    remote_fell_back_to_system_mix: bool,
    remote_source_changes: Vec<RemoteSourceChange>,
    microphone: Option<Value>,
    imported_source: Option<Value>,
    matter_ids: Vec<String>,
    identity: LocalIdentity,
    slides: Vec<Value>,
    pub(crate) notes: String,
    pub(crate) notes_rich: Option<RichNotes>,
    moments: Vec<NotebookMoment>,
    pub(crate) live: Option<LiveCaptions>,
    pub(crate) live_voice: Option<crate::live_voice::LiveVoiceSuggestions>,
    local: Track,
    remote: Option<Track>,
    lines: Vec<Line>,
    microphone_muted: bool,
    microphone_mute_spans: Vec<MicrophoneMuteSpan>,
    retention: AudioRetention,
    temporary_audio: Option<tempfile::TempDir>,
    // Keep ownership until the last audio writer has closed, including on an error path.
    lease: StageLease,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteSourceChange {
    at_ms: u64,
    mode: String,
    app: Option<String>,
    fell_back_to_system_mix: bool,
}

struct SessionClock {
    offset: UtcOffset,
    zone_id: Option<String>,
}

impl SessionClock {
    fn at(instant: OffsetDateTime, explicit_minutes: Option<i32>) -> io::Result<Self> {
        let system = UtcOffset::local_offset_at(instant).ok();
        let offset = if let Some(minutes) = explicit_minutes {
            minutes
                .checked_mul(60)
                .and_then(|seconds| UtcOffset::from_whole_seconds(seconds).ok())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "The recorded time zone offset is invalid.",
                    )
                })?
        } else {
            system.unwrap_or(UtcOffset::UTC)
        };
        let zone_id = if system == Some(offset) {
            iana_time_zone::get_timezone().ok()
        } else {
            None
        };
        Ok(Self { offset, zone_id })
    }
}

fn session_metadata(title: &str, matter_ids: &[String], identity: &LocalIdentity) -> Value {
    let mut metadata =
        json!({"schemaVersion":2,"title":title,"medium":"Other","matterIds":matter_ids});
    let name = identity.name.trim();
    if !name.is_empty() {
        let role = identity
            .role
            .as_deref()
            .map(str::trim)
            .filter(|role| !role.is_empty());
        metadata["participants"] = json!([{
            "id": "p-self",
            "name": name,
            "side": "Local",
            "role": role,
            "isSelf": true,
            "kind": "Named",
        }]);
    }
    metadata
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    seq: usize,
    kind: LineKind,
    source: LineSource,
    start_ms: u64,
    end_ms: u64,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    lang: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum LineKind {
    Marker,
    Segment,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
enum LineSource {
    Local,
    Remote,
    System,
}

impl LineSource {
    fn name(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Remote => "Remote",
            Self::System => "System",
        }
    }
}

impl Line {
    fn marker(elapsed_ms: u64, text: impl Into<String>) -> Self {
        Self {
            seq: 0,
            kind: LineKind::Marker,
            source: LineSource::System,
            start_ms: elapsed_ms,
            end_ms: elapsed_ms,
            text: text.into(),
            lang: None,
        }
    }
}

impl SessionWriter {
    #[cfg(test)]
    pub(crate) fn new(library: &Path, system: bool, matter_ids: Vec<String>) -> io::Result<Self> {
        Self::new_with_retention(
            library,
            system,
            matter_ids,
            AudioRetention::Wav,
            None,
            LocalIdentity::default(),
        )
    }

    pub(crate) fn new_with_retention(
        library: &Path,
        system: bool,
        matter_ids: Vec<String>,
        retention: AudioRetention,
        title: Option<String>,
        identity: LocalIdentity,
    ) -> io::Result<Self> {
        Self::create(
            library, system, matter_ids, retention, None, title, identity,
        )
    }

    pub(crate) fn new_import(
        library: &Path,
        split: bool,
        matter_ids: Vec<String>,
        retention: AudioRetention,
        identity: LocalIdentity,
    ) -> io::Result<Self> {
        let temporary_audio = (retention == AudioRetention::TranscriptOnly)
            .then(tempfile::tempdir)
            .transpose()?;
        Self::create(
            library,
            split,
            matter_ids,
            retention,
            temporary_audio,
            None,
            identity,
        )
    }

    fn create(
        library: &Path,
        system: bool,
        matter_ids: Vec<String>,
        retention: AudioRetention,
        temporary_audio: Option<tempfile::TempDir>,
        title: Option<String>,
        identity: LocalIdentity,
    ) -> io::Result<Self> {
        let library = library.canonicalize()?;
        if !local_library(&library)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose a local recording folder. Use the shared library for finished notebooks.",
            ));
        }
        let started = OffsetDateTime::now_utc();
        let clock_metadata = SessionClock::at(started, None)?;
        let suffix = Uuid::new_v4().simple().to_string();
        let date = started.date();
        let clock = format!("{:02}{:02}", started.hour(), started.minute());
        let id = format!("{date}_{clock}_Manual_recording-{suffix}");
        let title = title.unwrap_or_else(|| {
            let local = started.to_offset(clock_metadata.offset);
            format!(
                "Recording {} {:02}:{:02}",
                local.date(),
                local.hour(),
                local.minute()
            )
        });
        fs::create_dir_all(library.join("sessions"))?;
        let staging = library.join("recording-staging");
        fs::create_dir_all(&staging)?;
        let stage = staging.join(&id);
        let lease = StageLease::try_acquire(&staging, &id)?
            .ok_or_else(|| io::Error::other("Could not reserve a recording identifier."))?;
        fs::create_dir(&stage)?;
        let files = (|| {
            let audio_dir = temporary_audio
                .as_ref()
                .map(tempfile::TempDir::path)
                .or_else(|| {
                    (retention != AudioRetention::TranscriptOnly).then_some(stage.as_path())
                });
            let local = Track::new(audio_dir, "local.wav")?;
            let remote = if system {
                Some(Track::new(audio_dir, "remote.wav")?)
            } else {
                None
            };
            write_json(
                &stage.join("meta.json"),
                &session_metadata(&title, &matter_ids, &identity),
            )?;
            Ok::<_, io::Error>((local, remote))
        })();
        let (local, remote) = match files {
            Ok(tracks) => tracks,
            Err(problem) => {
                if fs::remove_dir_all(&stage).is_ok() {
                    lease.discard();
                }
                return Err(problem);
            }
        };
        Ok(Self {
            destination: library.join("sessions").join(&id),
            stage,
            lease,
            checkpoint: CheckpointWriter::default(),
            calendar_series_id: None,
            id,
            title,
            started,
            clock: clock_metadata,
            remote_mode: if system { "systemMix" } else { "auto" },
            remote_app: None,
            remote_fell_back_to_system_mix: false,
            remote_source_changes: Vec::new(),
            microphone: None,
            imported_source: None,
            matter_ids,
            identity,
            slides: Vec::new(),
            notes: String::new(),
            notes_rich: None,
            moments: Vec::new(),
            live: None,
            live_voice: None,
            local,
            remote,
            lines: Vec::new(),
            microphone_muted: false,
            microphone_mute_spans: Vec::new(),
            retention,
            temporary_audio,
        })
    }

    pub(crate) fn set_remote(
        &mut self,
        target: RemoteTarget,
        app: Option<String>,
        automatic_system_fallback: bool,
    ) {
        self.remote_mode = match target {
            RemoteTarget::None => "auto",
            RemoteTarget::System => "systemMix",
            RemoteTarget::Process(_) => "perProcess",
            RemoteTarget::Browser => "browserTab",
        };
        self.remote_app = app;
        self.remote_fell_back_to_system_mix =
            target == RemoteTarget::System && automatic_system_fallback;
    }

    pub(crate) fn prepare_remote_track(&mut self, target: RemoteTarget) -> io::Result<()> {
        if target != RemoteTarget::None && self.remote.is_none() {
            let dir =
                (self.retention != AudioRetention::TranscriptOnly).then(|| self.audio_work_dir());
            self.remote = Some(Track::new(dir, "remote.wav")?);
        }
        Ok(())
    }

    pub(crate) fn remote_switch_time(&self, elapsed: Duration) -> Duration {
        self.remote.as_ref().map_or(elapsed, |track| {
            elapsed.max(crate::samples_duration(track.samples, SAMPLE_RATE))
        })
    }

    pub(crate) fn record_remote_change(&mut self, at: Duration, source: &crate::RemoteAudio) {
        if let Some(live) = &mut self.live {
            live.flush_source(CaptionSource::Meeting);
        }
        if let Some(track) = &mut self.remote {
            track.resampler = Resampler::default();
            track.peak = 0;
        }
        let fallback = source.target == RemoteTarget::System && source.automatic_system_fallback;
        let (mode, text) = match source.target {
            RemoteTarget::None => ("microphoneOnly", "Meeting audio turned off.".to_owned()),
            RemoteTarget::System if fallback => (
                "systemMix",
                "Automatic meeting audio selected system audio. Other apps may be audible.".into(),
            ),
            RemoteTarget::System => ("systemMix", "Meeting audio changed to system audio.".into()),
            RemoteTarget::Process(_) => (
                "perProcess",
                format!(
                    "Meeting audio changed to {}.",
                    source.app.as_deref().unwrap_or("the selected app"),
                ),
            ),
            RemoteTarget::Browser => (
                "browserTab",
                "Waiting for audio from the paired Chrome meeting tab.".into(),
            ),
        };
        self.remote_source_changes.push(RemoteSourceChange {
            at_ms: millis(at),
            mode: mode.into(),
            app: source.app.clone(),
            fell_back_to_system_mix: fallback,
        });
        self.marker(at, text);
    }

    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    pub(crate) fn audio_work_dir(&self) -> &Path {
        self.temporary_audio
            .as_ref()
            .map_or(self.stage.as_path(), tempfile::TempDir::path)
    }

    pub(crate) fn is_microphone_muted(&self) -> bool {
        self.microphone_muted
    }

    pub(crate) fn has_meeting_content(&self) -> bool {
        self.has_meeting_media() || !self.notes.is_empty() || !self.moments.is_empty()
    }

    pub(crate) fn has_meeting_media(&self) -> bool {
        self.remote.as_ref().is_some_and(|track| track.captured) || !self.slides.is_empty()
    }

    pub(crate) fn discard(self) {
        let Self {
            stage,
            lease,
            live,
            local,
            remote,
            ..
        } = self;
        drop((live, local, remote));
        if fs::remove_dir_all(stage).is_ok() {
            lease.discard();
        }
    }

    pub(crate) fn set_microphone(&mut self, selection: &MicrophoneSelection) {
        self.microphone = Some(json!({
            "mode": if selection.pinned { "pinned" } else { "followDefault" },
            "id": selection.actual.id,
            "name": selection.actual.name,
            "fellBackToDefault": selection.fell_back_to_default,
        }));
    }

    /// Begin an intentional microphone mute at the session's sample clock. Any alignment gap
    /// before the user action remains a normal clock gap; subsequent zeros are explicitly tagged.
    pub(crate) fn mute_microphone(&mut self, at: Duration) -> io::Result<()> {
        if self.microphone_muted {
            return Ok(());
        }
        let boundary = samples_at(at).max(self.local.samples);
        self.microphone_mute_spans.push(MicrophoneMuteSpan {
            start_sample: boundary,
            end_sample: boundary,
        });
        self.local.peak = 0;
        self.local.resampler = Resampler::default();
        self.microphone_muted = true;
        self.local.pad(boundary, SilenceReason::ClockGap)
    }

    /// Stop extending the intentional interval once an unmute is acknowledged. The PCM gap is
    /// filled before the marker; a later first packet may be shifted forward by its device block.
    pub(crate) fn unmute_microphone(&mut self, at: Duration) -> io::Result<()> {
        if !self.microphone_muted {
            return Ok(());
        }
        let result = self.extend_microphone_mute(at);
        self.microphone_muted = false;
        result
    }

    fn extend_microphone_mute(&mut self, at: Duration) -> io::Result<()> {
        if !self.microphone_muted {
            return Ok(());
        }
        let Some(span) = self.microphone_mute_spans.last_mut() else {
            return Ok(());
        };
        // The original alignment write can fail after the microphone is already off.
        // Retry that gap separately so only the intentional interval is marked muted.
        self.local.pad(span.start_sample, SilenceReason::ClockGap)?;
        let end = samples_at(at).max(self.local.samples);
        let result = self.local.pad(end, SilenceReason::MicrophoneMute);
        span.end_sample = self.local.samples;
        result
    }

    fn write_metadata(&self) -> io::Result<()> {
        write_json(
            &self.stage.join("meta.json"),
            &session_metadata(&self.title, &self.matter_ids, &self.identity),
        )
    }

    pub(crate) fn audio_levels(&self, elapsed: Duration) -> crate::AudioLevels {
        crate::AudioLevels {
            microphone: if self.microphone_muted {
                0
            } else {
                self.local.level(elapsed)
            },
            meeting: self.remote.as_ref().map(|track| track.level(elapsed)),
        }
    }

    pub(crate) fn copy_import_source(
        &self,
        source: &Path,
        format: &str,
        cancelled: &AtomicBool,
    ) -> io::Result<(PathBuf, Option<SystemTime>)> {
        let target = self.stage.join("source");
        fs::create_dir(&target)?;
        let target = target.join(format!("original.{format}"));
        if !source.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Select an audio or video file.",
            ));
        }
        let mut input = File::open(source)?;
        let before = input.metadata()?;
        let mut output = File::create(&target)?;
        let mut buffer = [0; 65536];
        let mut copied = 0;
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Import cancelled.",
                ));
            }
            let count = input.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            output.write_all(&buffer[..count])?;
            copied += count as u64;
        }
        let after = input.metadata()?;
        if before.len() != after.len() || before.modified()? != after.modified()? {
            return Err(io::Error::other("The source file changed during import."));
        }
        if copied != before.len() {
            return Err(io::Error::other(
                "The source file was incomplete during import.",
            ));
        }
        output.sync_all()?;
        Ok((target, crate::import::source_time(&before)))
    }

    pub(crate) fn mark_import(
        &mut self,
        format: &str,
        name: &str,
        time: Option<ImportDate>,
        spec: WavSpec,
        frames: u64,
        separate_tracks: bool,
    ) -> io::Result<()> {
        if let Some(time) = time {
            let started = OffsetDateTime::from(time.instant);
            self.clock = SessionClock::at(started, time.utc_offset_minutes)?;
            self.started = started;
        }
        self.title = name.to_owned();
        let basename = format!("original.{format}");
        let relative = format!("source/{basename}");
        let source = SealedFile::for_path(&self.stage.join(&relative), &relative, None)?;
        self.imported_source = Some(json!({
            "fileName": basename, "sha256": source.sha256, "fileSizeBytes": source.size_bytes,
            "containerFormat": format, "decodedDurationMs": frames * 1_000 / u64::from(spec.sample_rate),
            "decodedSampleRate": spec.sample_rate, "decodedChannels": spec.channels,
            "channelMapping": if separate_tracks { "split" } else if spec.channels == 1 { "mono" } else { "downmix" },
        }));
        self.write_metadata()
    }

    pub(crate) fn append(&mut self, packet: CapturePacket, offset: Duration) -> io::Result<()> {
        let at = offset.saturating_add(packet.elapsed);
        let (source, track) = match packet.source {
            // A callback can already be in flight when the physical stream is dropped.
            AudioSource::Microphone if self.microphone_muted => return Ok(()),
            AudioSource::Microphone => (CaptionSource::Microphone, &mut self.local),
            AudioSource::System => {
                let Some(remote) = &mut self.remote else {
                    return Ok(());
                };
                (CaptionSource::Meeting, remote)
            }
        };
        let voice = self.live_voice.as_mut().filter(|_| {
            source == CaptionSource::Meeting
                && self.live.as_ref().is_none_or(|live| !live.has_backlog())
        });
        if let Some((start_sample, pcm)) =
            track.append(&packet, at, self.live.is_some() || voice.is_some())?
        {
            if let Some(live) = &mut self.live {
                live.push(source, start_sample, &pcm);
            }
            if let Some(voice) = voice {
                voice.push(start_sample, &pcm);
            }
        }
        Ok(())
    }

    pub(crate) fn marker(&mut self, at: Duration, text: impl Into<String>) {
        self.lines.push(Line::marker(millis(at), text));
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.id
    }

    pub(crate) fn mark_moment(&mut self, moment: NotebookMoment) {
        self.moments.push(moment);
    }

    pub(crate) fn add_slide(
        &mut self,
        path: &Path,
        at: Duration,
        provider: &str,
        hash: &str,
        pinned: bool,
    ) -> io::Result<()> {
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid slide path"))?;
        let id = name
            .strip_suffix(".jpg")
            .and_then(|name| Uuid::parse_str(name).ok())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "Invalid slide identifier")
            })?;
        if !path.starts_with(self.stage.join("notebook/slides"))
            || name != format!("{}.jpg", id.simple())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid slide file",
            ));
        }
        self.slides.push(json!({
            "id": id.to_string(), "fileName": name, "elapsedMs": millis(at),
            "provider": provider, "pinned": pinned, "sha256": hash,
        }));
        Ok(())
    }

    pub(super) fn save_teams_slide(&mut self, slide: &SaveSlide, at: Duration) -> io::Result<()> {
        if slide.shared.is_cancelled() {
            return Err(teams_slides::stopped());
        }
        if self.slides.len() >= 1_000
            || slide.jpeg.is_empty()
            || slide.jpeg.len() > teams_slides::MAX_SLIDE_BYTES
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The captured image exceeds notebook limits.",
            ));
        }
        let directory = self.stage.join("notebook/slides");
        fs::create_dir_all(&directory)?;
        let path = directory.join(format!("{}.jpg", Uuid::new_v4().simple()));
        let mut temporary = tempfile::Builder::new()
            .prefix(".teams-slide-")
            .tempfile_in(&directory)?;
        temporary.write_all(&slide.jpeg)?;
        temporary.as_file().sync_all()?;
        let hash = hex::encode(Sha256::digest(&slide.jpeg));
        slide.shared.publish(|| {
            if !teams_slides::fresh(slide.fresh_at, Instant::now()) {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Waiting for a fresh presentation image.",
                ));
            }
            temporary
                .persist_noclobber(&path)
                .map_err(|error| error.error)?;
            if let Err(error) = self.add_slide(&path, at, &slide.source, &hash, slide.pinned) {
                let _ = fs::remove_file(&path);
                return Err(error);
            }
            Ok(())
        })
    }

    pub(crate) fn checkpoint(&mut self, elapsed: Duration) -> io::Result<Option<io::Error>> {
        self.extend_microphone_mute(elapsed)?;
        for track in [Some(&mut self.local), self.remote.as_mut()]
            .into_iter()
            .flatten()
        {
            if let Some(writer) = &mut track.writer {
                writer.flush().map_err(wav_error)?;
            }
        }
        let mut checkpoint = std::mem::take(&mut self.checkpoint);
        let problem = checkpoint.save(self, elapsed).err();
        self.checkpoint = checkpoint;
        Ok(problem)
    }

    pub(crate) fn finish(
        self,
        elapsed: Duration,
        speech: Option<&Configuration>,
        cancelled: &AtomicBool,
        ready_to_transcribe: impl FnOnce(),
    ) -> io::Result<crate::FinishedRecording> {
        self.finish_with_progress(
            elapsed,
            speech,
            cancelled,
            |_, _| {},
            ready_to_transcribe,
            || {},
        )
    }

    pub(crate) fn finish_with_progress(
        self,
        elapsed: Duration,
        speech: Option<&Configuration>,
        cancelled: &AtomicBool,
        staged: impl FnOnce(&str, Option<&RichNotes>),
        ready_to_transcribe: impl FnOnce(),
        ready_to_save: impl FnOnce(),
    ) -> io::Result<crate::FinishedRecording> {
        let stage = self.stage.clone();
        self.finish_inner(
            elapsed,
            speech,
            cancelled,
            staged,
            ready_to_transcribe,
            ready_to_save,
        )
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "Could not finalize the recording. Recording recovery folder: {}. {error}",
                    stage.display()
                ),
            )
        })
    }

    fn finish_inner(
        mut self,
        elapsed: Duration,
        speech: Option<&Configuration>,
        cancelled: &AtomicBool,
        staged: impl FnOnce(&str, Option<&RichNotes>),
        ready_to_transcribe: impl FnOnce(),
        ready_to_save: impl FnOnce(),
    ) -> io::Result<crate::FinishedRecording> {
        self.extend_microphone_mute(elapsed)?;
        let transcript_only = self.retention == AudioRetention::TranscriptOnly;
        if !transcript_only && let Some(live) = &mut self.live {
            // Let the last words decode while we finalize and seal the audio files.
            live.flush();
        }
        if self.imported_source.is_some() {
            self.marker(elapsed, "Media import completed.");
        } else {
            self.marker(elapsed, "Recording stopped.");
        }
        if !self.notes.is_empty()
            || self.notes_rich.is_some()
            || !self.slides.is_empty()
            || !self.moments.is_empty()
        {
            write_notebook(
                &self.stage,
                &self.notes,
                self.notes_rich.as_ref(),
                &self.moments,
                &self.slides,
            )?;
        }
        if !self.local.captured {
            self.marker(elapsed, "No microphone frames were received.");
        }
        if self.remote.as_ref().is_some_and(|track| !track.captured) {
            self.marker(elapsed, "No meeting audio frames were received.");
        }
        if self.imported_source.is_none() {
            let _ = self.checkpoint(elapsed)?;
        }
        staged(&self.notes, self.notes_rich.as_ref());
        let total_samples = samples_at(elapsed)
            .max(self.local.samples)
            .max(self.remote.as_ref().map_or(0, |track| track.samples));
        let duration_ms = millis(elapsed).max(total_samples * 1000 / u64::from(SAMPLE_RATE));
        let sources = if self.remote.is_some() {
            vec!["Local", "Remote"]
        } else {
            vec!["Local"]
        };
        let pcm_dir = self.audio_work_dir().to_path_buf();
        let captured = [
            self.local.captured,
            self.remote.as_ref().is_some_and(|track| track.captured),
        ];
        let mut tracks = Vec::new();
        let mut audio_spans = Vec::new();
        let retained_sources = if transcript_only {
            &[][..]
        } else {
            sources.as_slice()
        };
        for (index, track) in [Some(self.local), self.remote].into_iter().enumerate() {
            let Some(mut track) = track else { continue };
            track.pad(total_samples, SilenceReason::EndPad)?;
            let Some(writer) = track.writer else { continue };
            writer.finalize().map_err(wav_error)?;
            let path = pcm_dir.join(track.filename);
            OpenOptions::new().write(true).open(&path)?.sync_all()?;
            tracks.push((
                [LineSource::Local, LineSource::Remote][index],
                path,
                track.captured,
            ));
            if !transcript_only {
                audio_spans.push((TRACK_FILES[index], track.fabricated));
            }
        }
        let speech = speech.map_or_else(SpeechOutcome::default, |config| {
            ready_to_transcribe();
            let live = self.live.take().map(|feed| feed.finish(cancelled));
            if transcript_only && self.imported_source.is_none() {
                return finish_live_only(live, captured, duration_ms, cancelled, &mut self.lines);
            }
            finish_transcript(
                config,
                tracks,
                live,
                duration_ms,
                cancelled,
                &mut self.lines,
                transcript_only,
            )
        });
        let (count, marker_count) = write_transcript(
            &self.stage,
            &self.destination,
            &self.title,
            &self.matter_ids,
            &mut self.lines,
        )?;
        ready_to_save();
        let mut files = Vec::new();
        let mut obsolete_pcm = Vec::new();
        let mut notices = speech.failure.into_iter().collect::<Vec<_>>();
        for (names, spans) in audio_spans {
            let (name, warning) = retained_audio(&self.stage, names, self.retention);
            if let Some(warning) = warning {
                notices.push(warning.to_string());
            }
            if name != names.0 {
                obsolete_pcm.push(names.0);
            }
            files.push(SealedFile::for_path(
                &self.stage.join(name),
                name,
                Some(spans),
            )?);
        }
        let ended = self.started + time::Duration::milliseconds(duration_ms as i64);
        let app = recorded_app(
            self.remote_mode,
            self.remote_app.as_deref(),
            self.remote_fell_back_to_system_mix,
        );
        let mut session = json!({
            "schemaVersion":4,"id":self.id,"app":app,"origin":if self.imported_source.is_some() {"imported"} else {"recorded"},
            "startedAtUtc":utc(self.started)?,"endedAtUtc":utc(ended)?,"utcOffsetMinutes":self.clock.offset.whole_minutes(),
            "timeZoneId":self.clock.zone_id,
            "durationMs":duration_ms,"sources":sources,"retainedAudioSources":retained_sources,
            "activeVersion":"v1","model":speech.model,"weightsFile":speech.weights_file,
            "backend":speech.backend,"language":speech.language.unwrap_or_default(),"segmentCount":count,
            "liveTranscriptSources":speech.live_transcript_sources,
            "markerCount":marker_count,"appVersion": concat!("rust-preview-", env!("CARGO_PKG_VERSION")),
            "microphoneMuteIntervals":self.microphone_mute_spans,
            "devices":{
                "mic":self.microphone.unwrap_or_else(|| json!({"mode":"followDefault"})),
                "remote":{"mode":self.remote_mode,"app":self.remote_app,"fellBackToSystemMix":self.remote_fell_back_to_system_mix},
            },
            "importedSource": self.imported_source,
        });
        if !self.remote_source_changes.is_empty() {
            session["remoteSourceChanges"] = json!(self.remote_source_changes);
        }
        if let Some(series) = self.calendar_series_id {
            session["calendarSeriesId"] = json!(series);
        }
        write_json(&self.stage.join("session.json"), &session)?;
        let original = self
            .imported_source
            .as_ref()
            .and_then(|source| source["fileName"].as_str())
            .map(|name| format!("source/{name}"));
        if let Some(original) = &original {
            files.push(SealedFile::for_path(
                &self.stage.join(original),
                original,
                None,
            )?);
        }
        write_manifest(&self.stage, &self.id, files)?;
        for name in obsolete_pcm {
            fs::remove_file(self.stage.join(name))?;
        }
        discard_checkpoint(&self.stage)?;
        publish(&self.stage, &self.destination)?;
        self.lease.discard();
        let library = self.destination.parent().and_then(Path::parent);
        let index_notice = library.and_then(|library| {
            sonafolio_notebook::matters::refresh_session_counts(library, &self.matter_ids)
                .err()
                .map(|error| {
                    format!(
                        "The recording was saved. Could not refresh the collection counts. {error}"
                    )
                })
        });
        notices.extend(index_notice);
        Ok(crate::FinishedRecording {
            path: self.destination,
            speech_failure: (!notices.is_empty()).then(|| notices.join(" ")),
        })
    }
}

#[derive(Default)]
struct SpeechOutcome {
    failure: Option<String>,
    language: Option<String>,
    backend: String,
    weights_file: Option<String>,
    model: String,
    // Source tracks with at least one caption written to v1 from live decoding.
    live_transcript_sources: Vec<LineSource>,
}

impl SpeechOutcome {
    fn observe(
        &mut self,
        language: Option<&str>,
        backend: &str,
        weights_file: Option<String>,
        model: String,
    ) {
        if let Some(language) = language.filter(|value| !value.is_empty()) {
            self.language = Some(match self.language.as_deref() {
                Some(previous) if previous != language => "mixed".into(),
                _ => language.to_owned(),
            });
        }
        if !backend.is_empty() {
            crate::record_backend(&mut self.backend, backend);
        }
        if weights_file.is_some() {
            self.weights_file = weights_file;
        }
        if !model.is_empty() {
            self.model = model;
        }
    }

    fn keep_live(
        &mut self,
        preview: CaptionTrack,
        source: LineSource,
        duration_ms: u64,
        lines: &mut Vec<Line>,
    ) {
        self.observe(
            preview.language.as_deref(),
            &preview.backend,
            preview.weights_file,
            preview.model,
        );
        let before = lines.len();
        lines.extend(preview.captions.into_iter().filter_map(|caption| {
            spoken_line(
                source,
                caption.start_ms,
                caption.end_ms,
                duration_ms,
                &caption.text,
                caption.language,
            )
        }));
        if lines.len() > before {
            self.live_transcript_sources.push(source);
        }
    }
}

fn finish_transcript(
    config: &Configuration,
    tracks: Vec<(LineSource, PathBuf, bool)>,
    live: Option<[CaptionTrack; 2]>,
    duration_ms: u64,
    cancelled: &AtomicBool,
    lines: &mut Vec<Line>,
    original_only: bool,
) -> SpeechOutcome {
    let mut outcome = SpeechOutcome::default();
    // Nano is only qualified for short live windows. If v1 has gaps, use
    // the configured offline fallback until Standard can publish a full version.
    let config = match &config.runtime {
        sonafolio_speech::Runtime::Cohere {
            nano: true,
            fallback,
            ..
        } => fallback.as_ref(),
        _ => config,
    };
    let mut transcriber = Transcriber::new(config);
    let mut live = live.into_iter().flatten();
    let mut cancellation = None;
    for (source, track, captured) in tracks {
        let mut preview = live.next();
        if !captured {
            continue;
        }
        // Live windows deliberately skip quiet frames and utterances shorter than
        // the voice gate. A successful window does not prove that the retained
        // source was fully transcribed, so final transcription is authoritative.
        // Live captions remain a fallback when the final pass fails or is cancelled.
        if let Some(complete) = preview.take_if(|track| {
            track.complete && track.checked_audio_coverage && !track.captions.is_empty()
        }) {
            outcome.keep_live(complete, source, duration_ms, lines);
            continue;
        }
        let transcript = transcriber
            .transcribe_offline_file(&track, cancelled, false, &mut |_| {})
            .and_then(|mut transcript| {
                crate::retranscribe::repair_suspect_output(
                    &mut transcriber,
                    &mut transcript,
                    source.name(),
                    &track,
                    duration_ms,
                    None,
                    cancelled,
                )?;
                Ok(transcript)
            });
        match transcript {
            Ok(result) => {
                outcome.observe(
                    result.language.as_deref(),
                    &result.backend,
                    Some(result.weights_file),
                    result.model,
                );
                lines.extend(result.segments.into_iter().filter_map(|segment| {
                    spoken_line(
                        source,
                        segment.start_ms,
                        segment.end_ms,
                        duration_ms,
                        &segment.text,
                        result
                            .language
                            .clone()
                            .filter(|language| language != "mixed"),
                    )
                }));
            }
            Err(error) => {
                if let Some(partial) = preview {
                    outcome.keep_live(partial, source, duration_ms, lines);
                }
                let message = if cancelled.load(Ordering::Relaxed) {
                    if cancellation.is_some() {
                        continue;
                    }
                    if original_only {
                        "Transcription cancelled. The original imported file is available."
                            .to_owned()
                    } else {
                        "Transcription cancelled. Recorded audio is available.".to_owned()
                    }
                } else {
                    format!("Could not transcribe {} audio. {error}", source.name())
                };
                if cancelled.load(Ordering::Relaxed) {
                    cancellation = Some(message.clone());
                } else {
                    lines.push(Line::marker(duration_ms, message.clone()));
                }
                outcome.failure = Some(message);
            }
        }
    }
    if let Some(message) = cancellation {
        lines.push(Line::marker(duration_ms, message));
    }
    outcome
}

fn finish_live_only(
    live: Option<[CaptionTrack; 2]>,
    captured: [bool; 2],
    duration_ms: u64,
    cancelled: &AtomicBool,
    lines: &mut Vec<Line>,
) -> SpeechOutcome {
    let mut outcome = SpeechOutcome::default();
    let mut incomplete = false;
    for (index, track) in live.unwrap_or_default().into_iter().enumerate() {
        if captured[index] {
            incomplete |= !track.complete;
            outcome.keep_live(
                track,
                [LineSource::Local, LineSource::Remote][index],
                duration_ms,
                lines,
            );
        }
    }
    if cancelled.load(Ordering::Relaxed) {
        outcome.failure =
            Some("Transcription cancelled. The completed transcript was saved.".into());
    } else if incomplete {
        outcome.failure = Some(
            "Live transcription missed some audio. Only the completed transcript was saved.".into(),
        );
    }
    if let Some(message) = &outcome.failure {
        lines.push(Line::marker(duration_ms, message.clone()));
    }
    outcome
}

fn retained_audio(
    directory: &Path,
    (wav, flac): (&'static str, &'static str),
    retention: AudioRetention,
) -> (&'static str, Option<io::Error>) {
    if retention != AudioRetention::Flac {
        return (wav, None);
    }
    match encode_wav(&directory.join(wav), &directory.join(flac)) {
        Ok(()) => (flac, None),
        Err(error) => (
            wav,
            Some(io::Error::other(format!(
                "FLAC conversion failed. The {wav} recording was kept. {error}"
            ))),
        ),
    }
}

fn spoken_line(
    source: LineSource,
    start_ms: u64,
    end_ms: u64,
    duration_ms: u64,
    text: &str,
    lang: Option<String>,
) -> Option<Line> {
    let start_ms = start_ms.min(duration_ms);
    let end_ms = end_ms.min(duration_ms);
    let text = text.trim();
    if text.is_empty() || start_ms >= end_ms {
        return None;
    }
    Some(Line {
        seq: 0,
        kind: LineKind::Segment,
        source,
        start_ms,
        end_ms,
        text: text.to_owned(),
        lang,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SealedFile<'a> {
    name: &'a str,
    sha256: String,
    size_bytes: u64,
    modified_utc: String,
    sample_rate: u32,
    fabricated_silence_known: bool,
    fabricated_silence: Vec<SilenceSpan>,
}

impl<'a> SealedFile<'a> {
    fn for_path(path: &Path, name: &'a str, spans: Option<Vec<SilenceSpan>>) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let mut hash = Sha256::new();
        let mut buf = [0; 65536];
        loop {
            let count = file.read(&mut buf)?;
            if count == 0 {
                break;
            }
            hash.update(&buf[..count]);
        }
        Ok(Self {
            name,
            sha256: hex::encode(hash.finalize()),
            size_bytes: meta.len(),
            modified_utc: utc(OffsetDateTime::from(meta.modified()?))?,
            sample_rate: if spans.is_some() { SAMPLE_RATE } else { 0 },
            fabricated_silence_known: spans.is_some(),
            fabricated_silence: spans.unwrap_or_default(),
        })
    }
}

fn recorded_app(mode: &str, remote_app: Option<&str>, auto_fallback: bool) -> &'static str {
    match (mode, remote_app, auto_fallback) {
        ("browserTab", _, _) => "Browser",
        ("perProcess", Some("Zoom"), _) => "Zoom",
        ("perProcess", Some("Webex" | "Webex Meetings"), _) => "Webex",
        ("systemMix", Some("Teams"), true) => "Teams",
        (
            "systemMix",
            Some(
                "Chrome" | "Microsoft Edge" | "Firefox" | "Safari" | "Brave" | "Opera" | "WebView2",
            ),
            true,
        ) => "Browser",
        _ => "Manual",
    }
}

fn write_notebook(
    stage: &Path,
    notes: &str,
    notes_rich: Option<&RichNotes>,
    moments: &[NotebookMoment],
    slides: &[Value],
) -> io::Result<()> {
    fs::create_dir_all(stage.join("notebook"))?;
    let mut notebook =
        json!({"schemaVersion":1,"notes":notes,"entries":moments,"slides":slides,"drafts":[]});
    if let Some(formatting) = notes_rich {
        formatting.validate(notes)?;
        notebook["notesRich"] = serde_json::to_value(formatting).map_err(io::Error::other)?;
    }
    write_json(&stage.join("notebook/notebook.json"), &notebook)
}

fn write_transcript(
    stage: &Path,
    destination: &Path,
    title: &str,
    matter_ids: &[String],
    lines: &mut [Line],
) -> io::Result<(usize, usize)> {
    lines.sort_by_key(|line| (line.start_ms, line.source));
    let vocabulary =
        sonafolio_notebook::vocabulary::Corrections::for_session(destination, matter_ids);
    let mut plain = String::new();
    let mut segments = 0;
    atomic_write(&stage.join("transcript.jsonl"), |transcript| {
        for (index, line) in lines.iter_mut().enumerate() {
            line.seq = index + 1;
            serde_json::to_writer(&mut *transcript, line).map_err(io::Error::other)?;
            writeln!(transcript)?;
            let text = if line.kind == LineKind::Segment {
                segments += 1;
                vocabulary.apply(&line.text)
            } else {
                std::borrow::Cow::Borrowed(line.text.as_str())
            };
            plain.push_str(&format!(
                "[{}] {}: {}\n",
                format_ms(line.start_ms),
                line.source.name(),
                text
            ));
        }
        Ok(())
    })?;
    for (name, header) in [
        ("transcript.txt", ""),
        ("transcript.md", "# Transcript\n\n"),
        ("session.txt", title),
    ] {
        atomic_write(&stage.join(name), |output| {
            output.write_all(header.as_bytes())?;
            if name == "session.txt" {
                output.write_all(b"\n\n")?;
            }
            output.write_all(plain.as_bytes())
        })?;
    }
    Ok((segments, lines.len() - segments))
}

fn write_manifest(stage: &Path, id: &str, mut files: Vec<SealedFile<'_>>) -> io::Result<()> {
    for name in ["session.json", "meta.json", "transcript.jsonl"] {
        files.push(SealedFile::for_path(&stage.join(name), name, None)?);
    }
    write_json(
        &stage.join("manifest.json"),
        &json!({
            "schemaVersion":1,"sessionId":id,"versionId":"v1","writtenAtUtc":utc(OffsetDateTime::now_utc())?,"files":files,
        }),
    )
}

fn publish(stage: &Path, destination: &Path) -> io::Result<()> {
    match fs::symlink_metadata(destination) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::rename(stage, destination),
        Err(error) => Err(error),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "A notebook with this recording identifier already exists.",
        )),
    }
}

fn write_json(path: &Path, value: &(impl Serialize + ?Sized)) -> io::Result<()> {
    atomic_write(path, |file| {
        serde_json::to_writer_pretty(file, value).map_err(io::Error::other)
    })
}

fn atomic_write(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<&mut File>) -> io::Result<()>,
) -> io::Result<()> {
    let mut temporary =
        tempfile::NamedTempFile::new_in(path.parent().expect("file inside a recording"))?;
    {
        let mut output = BufWriter::new(temporary.as_file_mut());
        write(&mut output)?;
        output.flush()?;
    }
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn samples_at(time: Duration) -> u64 {
    (time.as_nanos().saturating_mul(u128::from(SAMPLE_RATE)) / 1_000_000_000)
        .min(u128::from(u64::MAX)) as u64
}

fn millis(value: Duration) -> u64 {
    value.as_millis().min(u128::from(u64::MAX)) as u64
}
fn utc(value: OffsetDateTime) -> io::Result<String> {
    value.format(&Rfc3339).map_err(io::Error::other)
}
fn wav_error(value: hound::Error) -> io::Error {
    match value {
        hound::Error::IoError(error) => error,
        other => io::Error::other(other),
    }
}
fn format_ms(ms: u64) -> String {
    let s = ms / 1_000;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::Caption;
    use hound::WavReader;
    use sonafolio_notebook::Notebook;

    #[test]
    fn new_sessions_snapshot_local_identity_and_keep_it_when_rewriting_metadata() {
        let library = tempfile::tempdir().unwrap();
        let mut identity = LocalIdentity {
            name: " Élodie Martin ".into(),
            role: Some(" Analyste ".into()),
        };
        let mut writer = SessionWriter::new_with_retention(
            library.path(),
            false,
            Vec::new(),
            AudioRetention::Wav,
            None,
            identity.clone(),
        )
        .unwrap();
        identity.name.clear();
        writer.title = "Updated title".into();
        writer.write_metadata().unwrap();
        let metadata: Value =
            serde_json::from_slice(&fs::read(writer.stage.join("meta.json")).unwrap()).unwrap();
        assert_eq!(metadata["title"], "Updated title");
        assert_eq!(
            metadata["participants"],
            json!([{"id":"p-self","name":"Élodie Martin","side":"Local","role":"Analyste","isSelf":true,"kind":"Named"}])
        );
        assert!(
            session_metadata("Later", &[], &identity)
                .get("participants")
                .is_none()
        );
    }

    fn packet(source: AudioSource, at: u64, sample_rate: u32, length: usize) -> CapturePacket {
        CapturePacket {
            source,
            elapsed: Duration::from_millis(at),
            sample_rate,
            samples: vec![0.4; length],
        }
    }

    #[test]
    fn browser_startup_only_discards_a_recording_without_meeting_content() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(root.path(), true, Vec::new()).unwrap();
        writer
            .append(
                packet(AudioSource::Microphone, 0, 16_000, 160),
                Duration::ZERO,
            )
            .unwrap();
        assert!(!writer.has_meeting_content());
        writer.notes = "Keep my meeting notes.".into();
        assert!(writer.has_meeting_content());
        writer.notes.clear();
        writer
            .append(packet(AudioSource::System, 40, 16_000, 160), Duration::ZERO)
            .unwrap();
        assert!(writer.has_meeting_content());
    }

    #[test]
    fn finished_recording_opens_as_a_notebook_and_seals_aligned_audio_with_disclosed_gaps() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(root.path(), true, Vec::new()).unwrap();
        assert_eq!(
            fs::read_dir(root.path().join("sessions")).unwrap().count(),
            0
        );
        writer.marker(Duration::ZERO, "Recording started.");
        writer
            .append(
                packet(AudioSource::Microphone, 0, 48_000, 480),
                Duration::ZERO,
            )
            .unwrap();
        writer
            .append(packet(AudioSource::System, 40, 16_000, 160), Duration::ZERO)
            .unwrap();
        writer.marker(Duration::from_millis(70), "Recording paused.");
        writer.mark_moment(
            NotebookMoment::new(
                72,
                sonafolio_notebook::MomentKind::Action,
                "Check the audio",
            )
            .unwrap(),
        );
        writer
            .append(
                packet(AudioSource::Microphone, 100, 44_100, 441),
                Duration::ZERO,
            )
            .unwrap();
        let live_levels = writer.audio_levels(Duration::from_millis(120));
        assert!(live_levels.microphone > 60);
        assert!(live_levels.meeting.unwrap() > 60);
        let quiet_levels = writer.audio_levels(Duration::from_millis(700));
        assert_eq!(quiet_levels.microphone, 0);
        assert_eq!(quiet_levels.meeting, Some(0));
        let saved = writer
            .finish(
                Duration::from_millis(130),
                None,
                &AtomicBool::new(false),
                || {},
            )
            .unwrap();
        let book = Notebook::open(&saved.path).unwrap();
        let annotations = Notebook::read_annotations(&saved.path).unwrap();
        assert_eq!(annotations.entries.len(), 1);
        assert_eq!(annotations.entries[0].kind, "Action");
        assert_eq!(annotations.entries[0].elapsed_ms, 72);
        assert_eq!(annotations.entries[0].text, "Check the audio");
        assert_eq!(book.audio.len(), 2);
        assert_eq!(
            book.transcript
                .iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Recording event"; 3]
        );
        assert!(
            book.transcript
                .iter()
                .any(|row| row.text == "Recording paused.")
        );
        for path in book.audio {
            let audio = WavReader::open(path).unwrap();
            assert_eq!(audio.spec().sample_rate, SAMPLE_RATE);
            assert_eq!(audio.duration(), 2080);
        }
        let manifest: Value =
            serde_json::from_slice(&fs::read(saved.path.join("manifest.json")).unwrap()).unwrap();
        let remote = manifest["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == "remote.wav")
            .unwrap();
        assert_eq!(remote["fabricatedSilenceKnown"], true);
        assert_eq!(
            remote["fabricatedSilence"][0],
            json!({"startSample":0,"endSample":640,"reason":"clock-gap"})
        );
        assert_eq!(
            remote["fabricatedSilence"][1],
            json!({"startSample":800,"endSample":2080,"reason":"end-pad"})
        );
        assert_eq!(
            remote["sha256"],
            hex::encode(Sha256::digest(
                fs::read(saved.path.join("remote.wav")).unwrap()
            ))
        );
    }

    #[test]
    fn microphone_mute_zero_fills_only_local_track_and_survives_checkpoint_and_manifest() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(root.path(), true, Vec::new()).unwrap();
        writer
            .append(
                packet(AudioSource::Microphone, 0, 16_000, 1_600),
                Duration::ZERO,
            )
            .unwrap();
        writer
            .append(
                packet(AudioSource::System, 0, 16_000, 1_600),
                Duration::ZERO,
            )
            .unwrap();

        assert!(writer.audio_levels(Duration::from_millis(100)).microphone > 0);
        writer.mute_microphone(Duration::from_millis(100)).unwrap();
        writer.marker(Duration::from_millis(100), "microphone muted by user");
        writer
            .append(
                packet(AudioSource::System, 100, 16_000, 1_600),
                Duration::ZERO,
            )
            .unwrap();
        let muted_levels = writer.audio_levels(Duration::from_millis(100));
        assert_eq!(muted_levels.microphone, 0);
        assert!(muted_levels.meeting.is_some_and(|level| level > 0));
        assert!(
            writer
                .checkpoint(Duration::from_millis(200))
                .unwrap()
                .is_none()
        );
        let checkpoint: Value =
            serde_json::from_slice(&fs::read(writer.stage.join("recovery.json")).unwrap()).unwrap();
        assert_eq!(checkpoint["microphoneMuted"], true);
        assert_eq!(checkpoint["microphoneMuteSpans"][0]["startSample"], 1_600);
        assert_eq!(checkpoint["microphoneMuteSpans"][0]["endSample"], 3_200);
        assert_eq!(
            checkpoint["audio"][0]["fabricated"][0]["reason"],
            "microphone-mute"
        );

        writer
            .unmute_microphone(Duration::from_millis(200))
            .unwrap();
        writer.marker(Duration::from_millis(200), "microphone unmuted");
        writer
            .append(
                packet(AudioSource::Microphone, 200, 16_000, 1_600),
                Duration::ZERO,
            )
            .unwrap();
        writer
            .append(
                packet(AudioSource::System, 200, 16_000, 1_600),
                Duration::ZERO,
            )
            .unwrap();
        let finished = writer
            .finish(
                Duration::from_millis(300),
                None,
                &AtomicBool::new(false),
                || {},
            )
            .unwrap();

        let read = |name: &str| {
            WavReader::open(finished.path.join(name))
                .unwrap()
                .samples::<i16>()
                .map(Result::unwrap)
                .collect::<Vec<_>>()
        };
        let local = read("local.wav");
        let remote = read("remote.wav");
        assert_eq!(local.len(), 4_800);
        assert!(local[..1_600].iter().all(|sample| *sample != 0));
        assert!(local[1_600..3_200].iter().all(|sample| *sample == 0));
        assert!(local[3_200..].iter().all(|sample| *sample != 0));
        assert!(remote.iter().all(|sample| *sample != 0));

        let session: Value =
            serde_json::from_slice(&fs::read(finished.path.join("session.json")).unwrap()).unwrap();
        assert_eq!(
            session["microphoneMuteIntervals"],
            serde_json::json!([{"startSample":1_600,"endSample":3_200}])
        );
        let manifest: Value =
            serde_json::from_slice(&fs::read(finished.path.join("manifest.json")).unwrap())
                .unwrap();
        let local_seal = manifest["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["name"] == "local.wav")
            .unwrap();
        assert_eq!(
            local_seal["fabricatedSilence"][0]["reason"],
            "microphone-mute"
        );
    }

    #[test]
    fn cancelled_fallback_preserves_live_words_from_both_tracks() {
        let mut lines = Vec::new();
        let clip = |source, start, text: &str| Caption {
            source,
            start_ms: start,
            end_ms: start + 300,
            text: text.to_owned(),
            language: Some("fr".into()),
        };
        let live = [
            CaptionTrack {
                complete: true,
                captions: vec![clip(CaptionSource::Microphone, 100, "Microphone text")],
                backend: "vulkan".into(),
                language: Some("fr".into()),
                ..Default::default()
            },
            CaptionTrack {
                complete: false,
                captions: vec![clip(CaptionSource::Meeting, 750, "Meeting text")],
                backend: "cpu".into(),
                language: Some("fr".into()),
                ..Default::default()
            },
        ];
        let config = Configuration {
            executable: PathBuf::from("unused-whisper"),
            model: PathBuf::from("unused-weights"),
            language: Some("fr".into()),
            prompt: None,
            runtime: sonafolio_speech::Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(1),
        };
        let result = finish_transcript(
            &config,
            vec![
                (LineSource::Local, "local.wav".into(), true),
                (LineSource::Remote, "remote.wav".into(), true),
            ],
            Some(live),
            2_000,
            &AtomicBool::new(true),
            &mut lines,
            false,
        );
        assert_eq!(lines.len(), 3);
        assert_eq!(
            (lines[0].source, lines[0].start_ms, lines[0].text.as_str()),
            (LineSource::Local, 100, "Microphone text")
        );
        assert_eq!(
            (lines[1].source, lines[1].start_ms, lines[1].text.as_str()),
            (LineSource::Remote, 750, "Meeting text")
        );
        assert_eq!(lines[2].kind, LineKind::Marker);
        assert_eq!(result.language.as_deref(), Some("fr"));
        assert_eq!(result.backend, "mixed");
        assert_eq!(
            result.live_transcript_sources,
            [LineSource::Local, LineSource::Remote]
        );
    }

    #[test]
    fn retained_audio_with_no_live_windows_still_needs_final_transcription() {
        let config = Configuration {
            executable: PathBuf::from("unused-whisper"),
            model: PathBuf::from("unused-weights"),
            language: Some("en".into()),
            prompt: None,
            runtime: sonafolio_speech::Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(1),
        };
        let unexamined = CaptionTrack {
            complete: true,
            ..Default::default()
        };
        let mut lines = Vec::new();
        let result = finish_transcript(
            &config,
            vec![(LineSource::Local, "local.wav".into(), true)],
            Some([unexamined, CaptionTrack::default()]),
            2_000,
            &AtomicBool::new(true),
            &mut lines,
            false,
        );
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].kind, LineKind::Marker);
        assert!(result.failure.unwrap().contains("cancelled"));
        assert!(result.live_transcript_sources.is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn finished_offline_v1_skips_same_model_refinement() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = tempfile::tempdir().unwrap();
        let helper = scratch.path().join("whisper-fixture");
        fs::write(
            &helper,
            r#"#!/bin/sh
while [ "$1" != "-of" ]; do shift; done
printf '%s' '{"transcription":[{"text":"Merci","offsets":{"from":0,"to":100}}]}' > "$2.json"
"#,
        )
        .unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        let config = Configuration {
            executable: helper,
            model: scratch.path().join("ggml-base-q8_0.bin"),
            language: Some("fr".into()),
            prompt: None,
            runtime: sonafolio_speech::Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(5),
        };
        let mut writer = SessionWriter::new(scratch.path(), false, Vec::new()).unwrap();
        writer
            .append(
                packet(AudioSource::Microphone, 0, SAMPLE_RATE, 1_600),
                Duration::ZERO,
            )
            .unwrap();
        let saved = writer
            .finish(
                Duration::from_millis(100),
                Some(&config),
                &AtomicBool::new(false),
                || {},
            )
            .unwrap();
        assert_eq!(saved.speech_failure, None);
        let session: Value =
            serde_json::from_slice(&fs::read(saved.path.join("session.json")).unwrap()).unwrap();
        assert_eq!(session["segmentCount"], 1);
        assert_eq!(session["liveTranscriptSources"], json!([]));
        assert!(!crate::retranscribe::automatic_refinement_needed(&saved.path, &config).unwrap());
        let id = session["id"].as_str().unwrap();
        let report = sonafolio_notebook::verify_integrity(&saved.path, id, "v1")
            .unwrap()
            .unwrap();
        assert!(report.changed.is_empty() && report.missing.is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn final_pass_preserves_live_caption_when_offline_retry_still_repeats() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = tempfile::tempdir().unwrap();
        let track = scratch.path().join("local.wav");
        let spec = WavSpec {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let mut wav = WavWriter::create(&track, spec).unwrap();
        for _ in 0..SAMPLE_RATE * 27 {
            wav.write_sample(500_i16).unwrap();
        }
        wav.finalize().unwrap();
        let output = json!({
            "transcription": (0..8).map(|row| json!({
                "text": "Phantom words from nowhere",
                "offsets": {"from": row * 3000, "to": (row + 1) * 3000}
            })).collect::<Vec<_>>(),
        });
        let helper = scratch.path().join("whisper-fixture");
        fs::write(
            &helper,
            format!(
                "#!/bin/sh\ncase \" $* \" in *' --max-context 0 '*) ;; *) exit 2 ;; esac\nwhile [ \"$1\" != \"-of\" ]; do shift; done\nprintf '%s' '{output}' > \"$2.json\"\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        let config = Configuration {
            executable: helper,
            model: scratch.path().join("ggml-base-q8_0.bin"),
            language: None,
            prompt: None,
            runtime: sonafolio_speech::Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(5),
        };
        let preview = CaptionTrack {
            captions: vec![Caption {
                source: CaptionSource::Microphone,
                start_ms: 100,
                end_ms: 300,
                text: "Recovered live words".into(),
                language: Some("en".into()),
            }],
            ..Default::default()
        };
        let mut lines = Vec::new();
        let result = finish_transcript(
            &config,
            vec![(LineSource::Local, track, true)],
            Some([preview, CaptionTrack::default()]),
            27_000,
            &AtomicBool::new(false),
            &mut lines,
            false,
        );
        assert!(result.failure.unwrap().contains("still has repetitive"));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Recovered live words");
        assert_eq!(lines[1].kind, LineKind::Marker);
        assert_eq!(result.live_transcript_sources, [LineSource::Local]);
    }

    #[test]
    #[ignore = "requires a provisioned Whisper runtime, weights and a real speech WAV"]
    fn real_whisper_live_captions_keep_both_audio_sources_and_timestamps() {
        let fixture = |name| PathBuf::from(std::env::var_os(name).expect(name));
        let config = Configuration {
            executable: fixture("SONAFOLIO_TEST_WHISPER"),
            model: fixture("SONAFOLIO_TEST_MODEL"),
            language: Some("fr".into()),
            prompt: None,
            runtime: sonafolio_speech::Runtime::WhisperCpp {
                cpu_only: std::env::var_os("SONAFOLIO_TEST_CPU_ONLY").is_some(),
            },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(90),
        };
        let root = tempfile::tempdir().unwrap();
        let mut fixture_audio = WavReader::open(fixture("SONAFOLIO_TEST_WAV")).unwrap();
        let spec = fixture_audio.spec();
        assert_eq!(spec.channels, 1);
        let samples: Vec<_> = fixture_audio
            .samples::<i16>()
            .map(|sample| f32::from(sample.unwrap()) / 32768.0)
            .collect();
        let (live, feed) = LiveCaptions::start(config.clone()).unwrap();
        let mut writer = SessionWriter::new(root.path(), true, Vec::new()).unwrap();
        writer.live = Some(live);
        let rate = usize::try_from(spec.sample_rate).unwrap();
        let frame_size = rate / 50;
        for (source, offset_ms) in [
            (AudioSource::Microphone, 500),
            (AudioSource::System, 14_000),
        ] {
            for (index, frame) in samples.chunks(frame_size).enumerate() {
                let elapsed = Duration::from_millis(offset_ms)
                    + Duration::from_secs_f64((index * frame_size) as f64 / rate as f64);
                writer
                    .append(
                        CapturePacket {
                            source,
                            elapsed,
                            sample_rate: spec.sample_rate,
                            samples: frame.to_vec(),
                        },
                        Duration::ZERO,
                    )
                    .unwrap();
            }
        }
        writer.live.as_mut().unwrap().flush();
        let deadline = std::time::Instant::now() + Duration::from_secs(35);
        loop {
            let snapshot = feed.snapshot();
            assert_ne!(
                snapshot.status,
                crate::CaptionStatus::Degraded,
                "{:?}",
                snapshot.last_error
            );
            if snapshot.pending_windows == 0
                && [CaptionSource::Microphone, CaptionSource::Meeting]
                    .into_iter()
                    .all(|source| {
                        snapshot
                            .captions
                            .iter()
                            .any(|caption| caption.source == source && !caption.text.is_empty())
                    })
            {
                for caption in snapshot.captions {
                    eprintln!(
                        "{:?} {} ms: {}",
                        caption.source, caption.start_ms, caption.text
                    );
                }
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "No live captions from both audio sources"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let finished = writer
            .finish(
                Duration::from_secs(25),
                Some(&config),
                &AtomicBool::new(false),
                || {},
            )
            .unwrap();
        assert_eq!(finished.speech_failure, None);
        let book = Notebook::open(&finished.path).unwrap();
        assert_eq!(book.audio.len(), 2);
        assert!(book.transcript.iter().any(|row| row.source == "Local"
            && (500..12_000).contains(&row.start_ms)
            && !row.marker));
        assert!(book.transcript.iter().any(|row| row.source == "Remote"
            && (14_000..25_000).contains(&row.start_ms)
            && !row.marker));
        let provenance: Value =
            serde_json::from_slice(&fs::read(finished.path.join("session.json")).unwrap()).unwrap();
        assert_eq!(provenance["language"], "fr");
        assert!(
            !provenance["backend"]
                .as_str()
                .unwrap_or_default()
                .is_empty()
        );
        if let Some(expected) = std::env::var_os("SONAFOLIO_TEST_EXPECT_BACKEND") {
            assert_eq!(provenance["backend"], expected.to_string_lossy().as_ref());
        }
    }

    #[test]
    fn next_call_can_finish_while_the_first_is_still_transcribing() {
        let root = tempfile::tempdir().unwrap();
        let recording = |notes: &str| {
            let mut writer = SessionWriter::new(root.path(), false, vec![]).unwrap();
            writer.notes = notes.into();
            writer
                .append(
                    packet(AudioSource::Microphone, 0, 16_000, 160),
                    Duration::ZERO,
                )
                .unwrap();
            writer
        };
        let first = recording("First private notes");
        let stage = first.stage.clone();
        let config = Configuration {
            executable: root.path().join("missing-whisper"),
            model: root.path().join("weights.bin"),
            language: None,
            prompt: None,
            runtime: sonafolio_speech::Runtime::WhisperCpp { cpu_only: true },
            fallbacks: vec![],
            timeout: Duration::from_secs(2),
        };
        let (ready, wait) = std::sync::mpsc::channel();
        let (resume, gate) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            first.finish_with_progress(
                Duration::from_millis(30),
                Some(&config),
                &AtomicBool::new(false),
                |notes, _| {
                    assert_eq!(notes, "First private notes");
                    assert_eq!(Notebook::read_annotations(&stage).unwrap().notes, notes);
                },
                || {
                    ready.send(()).unwrap();
                    gate.recv_timeout(Duration::from_secs(30)).unwrap();
                },
                || {},
            )
        });
        wait.recv_timeout(Duration::from_secs(30)).unwrap();
        let second = recording("Second private notes")
            .finish(
                Duration::from_millis(30),
                None,
                &AtomicBool::new(false),
                || {},
            )
            .unwrap();
        assert_eq!(
            Notebook::open(&second.path).unwrap().notes,
            "Second private notes"
        );
        assert_eq!(Notebook::discover(root.path()).unwrap().len(), 1);
        resume.send(()).unwrap();
        let first = worker.join().unwrap().unwrap();
        assert_ne!(first.path, second.path);
        assert!(first.speech_failure.is_some());
        assert_eq!(
            Notebook::open(&first.path).unwrap().notes,
            "First private notes"
        );
        assert_eq!(
            Notebook::open(&second.path).unwrap().notes,
            "Second private notes"
        );
        assert_eq!(Notebook::discover(root.path()).unwrap().len(), 2);
    }

    #[test]
    fn transcription_failure_keeps_completed_audio() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(root.path(), false, Vec::new()).unwrap();
        writer
            .append(
                packet(AudioSource::Microphone, 0, 16_000, 160),
                Duration::ZERO,
            )
            .unwrap();
        let config = Configuration {
            executable: root.path().join("absent-whisper"),
            model: root.path().join("weights.bin"),
            language: None,
            prompt: None,
            runtime: sonafolio_speech::Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(2),
        };
        let saved = writer
            .finish(
                Duration::from_millis(30),
                Some(&config),
                &AtomicBool::new(false),
                || {},
            )
            .unwrap();
        assert!(saved.speech_failure.is_some());
        let book = Notebook::open(&saved.path).unwrap();
        assert_eq!(book.audio.len(), 1);
        assert!(
            book.transcript
                .iter()
                .any(|row| row.text.contains("Could not transcribe"))
        );
    }
}
