//! Local speech measurements using the same engines and audio windows as transcription.
pub use crate::calibration_profiles::{Profile, load, local_engine_signature, save, signature};
pub use crate::calibration_usage::ProcessUsage;

use crate::{
    Configuration, DecodeControl, Input, Runtime, Transcriber, Transcript, load_parakeet,
    transcribe_once, transcribe_once_with_control,
};
use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use std::{
    fmt,
    io::{self, Cursor},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

const SAMPLE_RATE: u32 = 16_000;
const MAX_AUDIO_SECONDS: u32 = 30;
const LIVE_AUDIO_SECONDS: u32 = 8;
pub const LIVE_REALTIME_LIMIT: f64 = 0.35;

#[derive(Clone, Copy, Debug)]
pub enum SampleIssue {
    Format,
    Short,
    Silent,
}

impl fmt::Display for SampleIssue {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Format => "Choose a readable PCM or float WAV recording.",
            Self::Short => "Choose a WAV with at least five seconds of speech.",
            Self::Silent => "Choose a WAV with audible speech.",
        })
    }
}

impl std::error::Error for SampleIssue {}

pub fn final_factor(profile: &Profile) -> f64 {
    profile.final_seconds / profile.audio_seconds
}

pub fn live_factor(profile: &Profile) -> Option<f64> {
    Some(profile.live_seconds? / profile.audio_seconds.min(f64::from(LIVE_AUDIO_SECONDS)))
}

/// A bounded in-memory sample. Audio and the generated transcript do not enter the profile store.
pub struct Sample {
    full: Arc<[u8]>,
    live: Arc<[u8]>,
    warmup: Arc<[u8]>,
    seconds: f64,
    pilot_reference: bool,
}

impl Sample {
    pub fn seconds(&self) -> f64 {
        self.seconds
    }

    /// Full normalized WAV bytes for bounded runtime qualification.
    pub fn full_wav_bytes(&self) -> &[u8] {
        &self.full
    }

    /// Attach the known English and French cues for the bundled pilot audio.
    pub fn with_pilot_reference(mut self) -> Self {
        self.pilot_reference = true;
        self
    }

    pub fn checks_pilot_reference(&self, configuration: &Configuration) -> bool {
        self.pilot_reference && configuration.language.is_none()
    }

    pub fn from_wav(path: &Path, cancelled: &AtomicBool) -> io::Result<Self> {
        check_cancelled(cancelled)?;
        let reader = WavReader::open(path).map_err(wav_error)?;
        let spec = reader.spec();
        if !(8_000..=384_000).contains(&spec.sample_rate) || !(1..=16).contains(&spec.channels) {
            return Err(sample_issue(SampleIssue::Format));
        }
        let frames = reader.duration().min(MAX_AUDIO_SECONDS * spec.sample_rate);
        if frames < 5 * spec.sample_rate {
            return Err(sample_issue(SampleIssue::Short));
        }
        let pcm = match (spec.sample_format, spec.bits_per_sample) {
            (SampleFormat::Int, bits @ (8 | 16 | 24 | 32)) => {
                let divisor = (1_u64 << (bits - 1)) as f32;
                normalize(
                    reader
                        .into_samples::<i32>()
                        .map(|n| n.map(|n| n as f32 / divisor)),
                    spec,
                    frames,
                    cancelled,
                )?
            }
            (SampleFormat::Float, 32) => {
                normalize(reader.into_samples::<f32>(), spec, frames, cancelled)?
            }
            _ => return Err(sample_issue(SampleIssue::Format)),
        };
        if !pcm.iter().any(|sample| sample.unsigned_abs() >= 64) {
            return Err(sample_issue(SampleIssue::Silent));
        }
        let live_frames = pcm.len().min((SAMPLE_RATE * LIVE_AUDIO_SECONDS) as usize);
        Ok(Self {
            full: encode(&pcm)?,
            live: encode(&pcm[..live_frames])?,
            warmup: encode(&pcm[..SAMPLE_RATE as usize])?,
            seconds: pcm.len() as f64 / f64::from(SAMPLE_RATE),
            pilot_reference: false,
        })
    }

    /// Convert a bounded interleaved decoded source into the same normalized sample used by WAV tests.
    pub fn from_pcm(
        samples: &[f32],
        sample_rate: u32,
        channels: u16,
        cancelled: &AtomicBool,
    ) -> io::Result<Self> {
        check_cancelled(cancelled)?;
        if !(8_000..=384_000).contains(&sample_rate)
            || !(1..=16).contains(&channels)
            || !samples.len().is_multiple_of(usize::from(channels))
            || samples.len() > (MAX_AUDIO_SECONDS * sample_rate) as usize * usize::from(channels)
        {
            return Err(sample_issue(SampleIssue::Format));
        }
        let frames = u32::try_from(samples.len() / usize::from(channels))
            .map_err(|_| sample_issue(SampleIssue::Format))?;
        if frames < 5 * sample_rate {
            return Err(sample_issue(SampleIssue::Short));
        }
        let spec = WavSpec {
            channels,
            sample_rate,
            bits_per_sample: 32,
            sample_format: SampleFormat::Float,
        };
        let pcm = normalize(samples.iter().copied().map(Ok), spec, frames, cancelled)?;
        if !pcm.iter().any(|sample| sample.unsigned_abs() >= 64) {
            return Err(sample_issue(SampleIssue::Silent));
        }
        let live_frames = pcm.len().min((SAMPLE_RATE * LIVE_AUDIO_SECONDS) as usize);
        Ok(Self {
            full: encode(&pcm)?,
            live: encode(&pcm[..live_frames])?,
            warmup: encode(&pcm[..SAMPLE_RATE as usize])?,
            seconds: pcm.len() as f64 / f64::from(SAMPLE_RATE),
            pilot_reference: false,
        })
    }
}

fn normalize(
    mut samples: impl Iterator<Item = hound::Result<f32>>,
    spec: WavSpec,
    frames: u32,
    cancelled: &AtomicBool,
) -> io::Result<Vec<i16>> {
    let mut pcm = Vec::with_capacity((MAX_AUDIO_SECONDS * SAMPLE_RATE) as usize);
    let mut remaining = spec.sample_rate;
    let mut sum = 0.0;
    for frame in 0..frames {
        if frame % 1024 == 0 {
            check_cancelled(cancelled)?;
        }
        let mut mono = 0.0;
        for _ in 0..spec.channels {
            let value = samples
                .next()
                .ok_or_else(|| sample_issue(SampleIssue::Format))?
                .map_err(wav_error)?;
            if !value.is_finite() {
                return Err(sample_issue(SampleIssue::Format));
            }
            mono += value.clamp(-1.0, 1.0);
        }
        mono /= f32::from(spec.channels);
        // Average the contributing input intervals when downsampling rather than dropping samples.
        let mut ticks = SAMPLE_RATE;
        while ticks >= remaining {
            sum += mono * remaining as f32;
            pcm.push((sum * 32768.0 / spec.sample_rate as f32) as i16);
            ticks -= remaining;
            remaining = spec.sample_rate;
            sum = 0.0;
        }
        sum += mono * ticks as f32;
        remaining -= ticks;
    }
    Ok(pcm)
}

fn encode(pcm: &[i16]) -> io::Result<Arc<[u8]>> {
    let mut output = Cursor::new(Vec::with_capacity(44 + pcm.len() * 2));
    let mut wav = WavWriter::new(
        &mut output,
        WavSpec {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        },
    )
    .map_err(wav_error)?;
    for sample in pcm {
        wav.write_sample(*sample).map_err(wav_error)?;
    }
    wav.finalize().map_err(wav_error)?;
    Ok(Arc::from(output.into_inner()))
}

pub(super) struct Probe {
    pub(super) usage: ProcessUsage,
    pub(super) load_seconds: Option<f64>,
}

/// Measure the exact runtime without fallback. A fallback would measure a different engine.
pub fn measure(
    configuration: &Configuration,
    sample: &Sample,
    signature: String,
    cancelled: &AtomicBool,
) -> io::Result<Profile> {
    check_cancelled(cancelled)?;
    let mut configuration = configuration.clone();
    configuration.prompt = None;
    configuration.timeout = configuration.timeout.min(Duration::from_secs(120));
    let result = match configuration.runtime {
        Runtime::Parakeet { .. } => measure_parakeet(&configuration, sample, cancelled)?,
        Runtime::FastFlowLmWhisper { .. } => measure_fastflowlm(&configuration, sample, cancelled)?,
        _ => measure_whisper(&configuration, sample, cancelled)?,
    };
    check_cancelled(cancelled)?;
    Ok(Profile {
        signature,
        backend: result.final_timing.backend,
        audio_seconds: sample.seconds,
        final_seconds: result.final_timing.seconds,
        load_seconds: result.load_seconds,
        live_seconds: result.live.as_ref().map(|timing| timing.seconds),
        final_bilingual_coverage: result.final_timing.bilingual_coverage,
        live_bilingual_coverage: result.live.and_then(|timing| timing.bilingual_coverage),
        peak_ram_bytes: result
            .usage
            .peak_ram()
            .filter(|bytes| *bytes > 0)
            .ok_or_else(|| {
                io::Error::other("The test could not read the speech process's memory use.")
            })?,
        peak_gpu_bytes: result.usage.peak_gpu().filter(|bytes| *bytes > 0),
        measured_at: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    })
}

struct Timing {
    backend: String,
    seconds: f64,
    bilingual_coverage: Option<bool>,
}

struct Measurement {
    final_timing: Timing,
    load_seconds: Option<f64>,
    live: Option<Timing>,
    usage: ProcessUsage,
}

fn measure_whisper(
    config: &Configuration,
    sample: &Sample,
    cancelled: &AtomicBool,
) -> io::Result<Measurement> {
    let mut probe = Probe {
        usage: ProcessUsage::new(matches!(
            config.runtime,
            Runtime::WhisperCpp { cpu_only: false } | Runtime::WhisperCppCoreMl
        )),
        load_seconds: None,
    };
    let start = Instant::now();
    let output = transcribe_once_with_control(
        config,
        Input::Pipe(&sample.full),
        cancelled,
        start,
        Some(&mut probe),
        &mut DecodeControl {
            offline: true,
            ..DecodeControl::default()
        },
    )?;
    let check_reference = sample.checks_pilot_reference(config);
    let final_timing = commit_timing(output, start, check_reference)?;
    let load_seconds = probe.load_seconds;
    let live_start = Instant::now();
    let live = transcribe_once(
        config,
        Input::Pipe(&sample.live),
        cancelled,
        live_start,
        Some(&mut probe),
    );
    let live = live_timing(
        live,
        live_start,
        &final_timing.backend,
        check_reference,
        cancelled,
    )?;
    Ok(Measurement {
        final_timing,
        load_seconds,
        live,
        usage: probe.usage,
    })
}

fn measure_parakeet(
    config: &Configuration,
    sample: &Sample,
    cancelled: &AtomicBool,
) -> io::Result<Measurement> {
    let mut transcriber = Transcriber::new(config);
    let startup = Instant::now();
    transcriber.parakeet = Some(load_parakeet(config, startup, cancelled)?);
    let load_seconds = startup.elapsed().as_secs_f64();
    let mut usage = ProcessUsage::new(false);
    transcriber.transcribe_parakeet(sample.warmup.as_ref(), cancelled)?;
    let start = Instant::now();
    let output = transcriber.transcribe_parakeet(sample.full.as_ref(), cancelled)?;
    let check_reference = sample.checks_pilot_reference(config);
    let mut final_timing = commit_timing(output, start, check_reference)?;
    if let Some(session) = &transcriber.parakeet {
        session.sample_usage(&mut usage);
    }
    let live_start = Instant::now();
    let live = transcriber.transcribe_parakeet(sample.live.as_ref(), cancelled);
    let live = live_timing(
        live,
        live_start,
        &final_timing.backend,
        check_reference,
        cancelled,
    )?;
    if let Some(session) = &transcriber.parakeet {
        session.sample_usage(&mut usage);
    }
    final_timing.seconds += load_seconds;
    Ok(Measurement {
        final_timing,
        load_seconds: Some(load_seconds),
        live,
        usage,
    })
}

fn measure_fastflowlm(
    config: &Configuration,
    sample: &Sample,
    cancelled: &AtomicBool,
) -> io::Result<Measurement> {
    use crate::managed_runtime::fastflowlm::Session;

    // Measure the exact backend directly. The recording transcriber can fall
    // back to Whisper.cpp, which must not populate a FastFlowLM profile.
    let start = Instant::now();
    let mut session = Session::start(&config.executable, &config.model, config.timeout, cancelled)?;
    let startup = start.elapsed();
    let mut usage = ProcessUsage::new(false);
    session.sample_calibration_usage(&mut usage);
    let transcribe = |session: &mut Session, wav: &[u8], seconds: f64, timeout| {
        session.transcribe_bytes(
            wav,
            Some((seconds * 1_000.0).round() as u64),
            config.language.as_deref(),
            None,
            timeout,
            cancelled,
        )
    };
    let full = transcribe(
        &mut session,
        &sample.full,
        sample.seconds,
        config.timeout.saturating_sub(startup),
    )?;
    let check_reference = sample.checks_pilot_reference(config);
    let final_timing = commit_timing(full, start, check_reference)?;
    session.sample_calibration_usage(&mut usage);
    let live_start = Instant::now();
    let live = transcribe(
        &mut session,
        &sample.live,
        sample.seconds.min(f64::from(LIVE_AUDIO_SECONDS)),
        config.timeout,
    );
    let live = live_timing(
        live,
        live_start,
        &final_timing.backend,
        check_reference,
        cancelled,
    )?;
    session.sample_calibration_usage(&mut usage);
    Ok(Measurement {
        final_timing,
        load_seconds: Some(startup.as_secs_f64()),
        live,
        usage,
    })
}

fn commit_timing(
    output: Transcript,
    started: Instant,
    check_reference: bool,
) -> io::Result<Timing> {
    let seconds = started.elapsed().as_secs_f64();
    if matches!(output.backend.as_str(), "" | "unknown" | "mixed") {
        return Err(io::Error::other(
            "The active transcription engine could not be verified.",
        ));
    }
    if !check_reference
        && !output.segments.iter().any(|segment| {
            let text = segment.text.trim();
            !(text.starts_with('[') && text.ends_with(']')
                || text.starts_with('(') && text.ends_with(')'))
                && text.chars().any(char::is_alphabetic)
        })
    {
        return Err(io::Error::other(
            "The sample did not return recognizable speech.",
        ));
    }
    Ok(Timing {
        backend: output.backend,
        seconds,
        bilingual_coverage: check_reference.then(|| preserves_pilot_cues(&output.segments)),
    })
}

/// Checks cue retention on the bundled sample with absolute sample timestamps.
pub fn preserves_pilot_cues(segments: &[crate::Segment]) -> bool {
    // The French turn begins after the English "new design on Friday" turn.
    // Allow a segment to straddle the switch or contain both turns.
    const SWITCH_MS: u64 = 4_300;
    let english = ["pilot", "agreed", "test", "design", "friday"];
    let french = ["je", "le", "prépare", "jeudi", "examen", "lundi"];
    let mut english_hits = [false; 5];
    let mut french_hits = [false; 6];
    let mut prototype = false;
    for segment in segments {
        for word in segment
            .text
            .split(|character: char| !character.is_alphabetic())
        {
            let word = word.to_lowercase();
            if segment.start_ms < SWITCH_MS
                && let Some(index) = english.iter().position(|cue| *cue == word)
            {
                english_hits[index] = true;
            }
            if segment.end_ms > SWITCH_MS {
                prototype |= word == "prototype";
                if let Some(index) = french.iter().position(|cue| *cue == word) {
                    french_hits[index] = true;
                }
            }
        }
    }
    english_hits.iter().filter(|hit| **hit).count() >= 2
        && prototype
        && french_hits.iter().filter(|hit| **hit).count() >= 2
}

fn live_timing(
    result: io::Result<Transcript>,
    started: Instant,
    expected: &str,
    check_reference: bool,
    cancelled: &AtomicBool,
) -> io::Result<Option<Timing>> {
    check_cancelled(cancelled)?;
    Ok(result
        .and_then(|output| commit_timing(output, started, check_reference))
        .ok()
        .filter(|timing| timing.backend == expected))
}

pub(super) fn reported_load_seconds(log: &str) -> Option<f64> {
    let ms = log.lines().find_map(|line| {
        let line = line.trim_start().strip_prefix("whisper_print_timings:")?;
        let line = line.trim_start().strip_prefix("load time")?;
        let value = line.trim_start().strip_prefix('=')?.trim();
        value.strip_suffix("ms")?.trim().parse::<f64>().ok()
    })?;
    (ms.is_finite() && ms >= 0.0).then_some(ms / 1000.0)
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Speech test cancelled.",
        ));
    }
    Ok(())
}

fn sample_issue(issue: SampleIssue) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, issue)
}

fn wav_error(error: hound::Error) -> io::Error {
    match error {
        hound::Error::IoError(error) => error,
        _ => sample_issue(SampleIssue::Format),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pilot_cues_require_both_spoken_languages() {
        let english = || crate::Segment {
            text: "For the pilot, we agreed to test the new design on Friday.".into(),
            start_ms: 0,
            end_ms: 4_200,
        };
        let french = crate::Segment {
            text: "Je prépare le prototype jeudi.".into(),
            start_ms: 4_400,
            end_ms: 7_200,
        };
        assert!(preserves_pilot_cues(&[english(), french]));
        assert!(!preserves_pilot_cues(&[english()]));
        assert!(!preserves_pilot_cues(&[
            english(),
            crate::Segment {
                text: "I'll prepare the prototype Thursday.".into(),
                start_ms: 4_400,
                end_ms: 7_200,
            }
        ]));
    }

    #[test]
    fn normalizes_stereo_48_khz_and_caps_input_read() {
        let spec = WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let input = std::iter::repeat_n([0.5, 0.0], 8 * 48_000)
            .flatten()
            .map(Ok);
        let frames = 5 * 48_000;
        let pcm = normalize(input, spec, frames, &AtomicBool::new(false)).unwrap();
        assert_eq!(pcm.len(), 5 * SAMPLE_RATE as usize);
        assert!(pcm.iter().all(|sample| *sample == 8_192));
    }

    #[test]
    fn decoded_pcm_uses_the_bounded_calibration_sample_path() {
        let input = std::iter::repeat_n(0.25_f32, 5 * 48_000).collect::<Vec<_>>();
        let sample = Sample::from_pcm(&input, 48_000, 1, &AtomicBool::new(false)).unwrap();
        assert_eq!(sample.seconds, 5.0);
        assert_eq!(sample.full.len(), 44 + 5 * SAMPLE_RATE as usize * 2);
        assert_eq!(sample.live.len(), 44 + 5 * SAMPLE_RATE as usize * 2);
    }

    #[test]
    fn measures_startup_only_from_the_runtime_load_line() {
        assert_eq!(
            reported_load_seconds("whisper_print_timings:    load time =   294.11 ms\n"),
            Some(294.11 / 1000.0)
        );
        assert_eq!(
            reported_load_seconds("whisper_print_timings:    load time =   inf ms"),
            None
        );
    }
}
