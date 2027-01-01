//! Redetect language across a long Whisper track. Whisper chooses one language per
//! invocation, even when its decoder history is disabled.

pub(super) mod silence;

use super::{DecodeControl, Input, Transcriber, Transcript, strip_duplicate_prefix};
use hound::{SampleFormat, WavReader, WavWriter};
use std::{
    io::{self, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const RATE: u32 = 16_000;
const FRAME: u32 = RATE / 10;
const PAUSE: u32 = 5 * FRAME;
const PADDING: u32 = 2 * FRAME;
const OVERLAP: u32 = 5 * FRAME;
const MAX_WINDOW: u32 = 12 * RATE;
// This only places a boundary in a quiet gap. Even weaker samples are decoded.
const QUIET_PEAK: u16 = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Window {
    start: u32,
    owned_from: u32,
    end: u32,
}

impl Transcriber<'_> {
    pub(super) fn transcribe_offline_windows(
        &mut self,
        path: &Path,
        cancelled: &AtomicBool,
        retry: bool,
        progress: &mut dyn FnMut(u8),
    ) -> Option<io::Result<Transcript>> {
        let started = Instant::now();
        let mut reader = WavReader::open(path).ok()?;
        let spec = reader.spec();
        let duration = reader.duration();
        if spec.sample_rate != RATE
            || spec.channels != 1
            || spec.sample_format != SampleFormat::Int
            || spec.bits_per_sample != 16
            || duration <= MAX_WINDOW
        {
            return None;
        }
        let timeout = self.config.timeout;
        let mut run = || {
            let windows = plan(&mut reader, cancelled, started, timeout)?;
            // A verified all-zero track needs no decoder process.
            if windows.is_empty() {
                progress(100);
                return Ok(Some(silence::empty_transcript(self.config)));
            }
            let scratch = tempfile::tempdir()?;
            let mut config = self.config.clone();
            #[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
            let mut server = None;
            let mut transcript = None;
            // The macOS CLI redetects language for each file while reusing the model.
            // Keep the batch small for progress updates and bounded temporary audio.
            let mut batch_size = if cfg!(target_os = "macos")
                && config
                    .executable
                    .file_name()
                    .is_some_and(|name| name == "whisper-cli")
                && self.fallback.is_none()
            {
                4
            } else {
                1
            };
            let mut pending = windows.as_slice();
            while !pending.is_empty() {
                let batch = &pending[..pending.len().min(batch_size)];
                let mut files = Vec::new();
                for (i, window) in batch.iter().enumerate() {
                    let clip = scratch.path().join(format!("{i}.wav"));
                    remaining(cancelled, started, timeout)?;
                    reader.seek(window.start).map_err(io::Error::other)?;
                    let mut writer = WavWriter::create(&clip, spec).map_err(io::Error::other)?;
                    for sample in reader
                        .samples::<i16>()
                        .take((window.end - window.start) as usize)
                    {
                        writer
                            .write_sample(sample.map_err(io::Error::other)?)
                            .map_err(io::Error::other)?;
                    }
                    writer.finalize().map_err(io::Error::other)?;
                    files.push(clip);
                }
                let mut control = DecodeControl {
                    offline: true,
                    retry,
                    windowed: true,
                    #[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
                    server: server.take(),
                    extra_files: &files[1..],
                    ..Default::default()
                };
                let input = Input::File(&files[0]);
                let first = if batch.len() > 1 {
                    match super::transcribe_once_with_control(
                        &config,
                        input,
                        cancelled,
                        started,
                        None,
                        &mut control,
                    ) {
                        Ok(first) if control.extra_results.len() == batch.len() - 1 => first,
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::Interrupted | io::ErrorKind::TimedOut
                            ) =>
                        {
                            return Err(error);
                        }
                        // Discard incomplete batches and retry the same windows
                        // individually with the normal driver fallbacks.
                        _ => {
                            batch_size = 1;
                            continue;
                        }
                    }
                } else {
                    config.timeout = remaining(cancelled, started, timeout)?;
                    if let Some(active) = &mut self.fallback {
                        active.timeout = config.timeout;
                    }
                    let output = super::transcribe_whisper(
                        &config,
                        input,
                        cancelled,
                        &mut self.fallback,
                        &mut control,
                    );
                    if let Some(active) = &mut self.fallback {
                        active.timeout = timeout;
                    }
                    output?
                };
                #[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
                {
                    server = control.server.take();
                }
                for (window, output) in batch
                    .iter()
                    .zip(std::iter::once(first).chain(control.extra_results))
                {
                    append(&mut transcript, output, *window)?;
                    progress((u64::from(window.end) * 99 / u64::from(duration)) as u8);
                }
                pending = &pending[batch.len()..];
            }
            progress(100);
            Ok(transcript)
        };
        run().transpose()
    }
}

fn remaining(cancelled: &AtomicBool, started: Instant, timeout: Duration) -> io::Result<Duration> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "transcription cancelled",
        ));
    }
    let remaining = timeout.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "offline transcription timed out",
        ));
    }
    Ok(remaining)
}

fn plan(
    wav: &mut WavReader<impl Read>,
    cancelled: &AtomicBool,
    started: Instant,
    timeout: Duration,
) -> io::Result<Vec<Window>> {
    let duration = wav.duration();
    let mut samples = wav.samples::<i16>();
    let mut windows = Vec::new();
    let mut active = None;
    let mut voiced_until = 0;
    let mut above_quiet = false;
    let mut quiet_samples = 0;
    for frame_start in (0..duration).step_by(FRAME as usize) {
        remaining(cancelled, started, timeout)?;
        let frame_end = frame_start.saturating_add(FRAME).min(duration);
        let mut peak = 0;
        for sample in samples.by_ref().take((frame_end - frame_start) as usize) {
            peak = peak.max(sample.map_err(io::Error::other)?.unsigned_abs());
        }
        if peak > QUIET_PEAK {
            // A pause can contain both room tone and digital silence. A full
            // stretch of zeros already closed the window and reset above_quiet.
            if above_quiet
                && quiet_samples >= PAUSE
                && let Some((start, owned_from)) = active
            {
                let cut = frame_start - PADDING;
                windows.push(Window {
                    start,
                    owned_from,
                    end: cut,
                });
                active = Some((cut - PADDING, cut));
            }
            above_quiet = true;
            quiet_samples = 0;
        } else {
            quiet_samples += frame_end - frame_start;
        }
        // Keep even very quiet and very short sounds. Only digital silence is skipped.
        if peak != 0 {
            voiced_until = frame_end;
            active.get_or_insert_with(|| {
                let start = frame_start.saturating_sub(PADDING);
                (start, start)
            });
        }
        let Some((start, owned_from)) = active else {
            continue;
        };
        let quiet = frame_end - voiced_until;
        let at_limit = frame_end - start >= MAX_WINDOW;
        if quiet >= PAUSE || at_limit || frame_end == duration {
            if voiced_until > owned_from {
                windows.push(Window {
                    start,
                    owned_from,
                    end: voiced_until.saturating_add(PADDING).min(frame_end),
                });
            }
            active = (at_limit && quiet < PADDING && frame_end < duration)
                .then(|| (frame_end - OVERLAP, frame_end));
            above_quiet = false;
            quiet_samples = 0;
        }
    }
    Ok(windows)
}

fn millis(samples: u32) -> u64 {
    u64::from(samples) * 1_000 / u64::from(RATE)
}

fn append(
    combined: &mut Option<Transcript>,
    mut next: Transcript,
    window: Window,
) -> io::Result<()> {
    let mut segments = std::mem::take(&mut next.segments);
    if segments.is_empty() {
        next.language = None;
    }
    let output = match combined {
        Some(output) => {
            if output.weights_file != next.weights_file || output.model != next.model {
                return Err(io::Error::other(
                    "The speech model changed during offline transcription.",
                ));
            }
            if output.backend != next.backend {
                output.backend = "mixed".into();
            }
            if output.initialized_ggml_backend != next.initialized_ggml_backend {
                output.initialized_ggml_backend = None;
            }
            if let Some(language) = next.language {
                if let Some(previous) = &output.language {
                    if previous != &language {
                        output.language = Some("mixed".into());
                    }
                } else {
                    output.language = Some(language);
                }
            }
            output
        }
        None => combined.insert(next),
    };
    for segment in &mut segments {
        let start = segment.start_ms.saturating_add(millis(window.start));
        segment.start_ms = start.max(millis(window.owned_from));
        segment.end_ms = segment
            .end_ms
            .saturating_add(millis(window.start))
            .min(millis(window.end));
        if segment.end_ms <= segment.start_ms {
            continue;
        }
        if start < millis(window.owned_from)
            && let Some(previous) = output.segments.last()
            && previous.end_ms >= millis(window.start)
        {
            segment.text = strip_duplicate_prefix(&previous.text, &segment.text, 3);
        }
    }
    output.segments.extend(
        segments
            .into_iter()
            .filter(|segment| segment.end_ms > segment.start_ms && !segment.text.trim().is_empty()),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn windows(input: &[(u32, i16)]) -> Vec<Window> {
        let mut buffer = Cursor::new(Vec::new());
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: RATE,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let mut wav = WavWriter::new(&mut buffer, spec).unwrap();
        for &(frames, value) in input {
            for _ in 0..frames * FRAME {
                wav.write_sample(value).unwrap();
            }
        }
        wav.finalize().unwrap();
        buffer.set_position(0);
        let mut wav = WavReader::new(buffer).unwrap();
        plan(
            &mut wav,
            &AtomicBool::new(false),
            Instant::now(),
            Duration::from_secs(5),
        )
        .unwrap()
    }

    #[test]
    fn long_digital_silence_returns_without_starting_whisper() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("silence.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: RATE,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let mut wav = WavWriter::create(&path, spec).unwrap();
        for _ in 0..(MAX_WINDOW + RATE) {
            wav.write_sample(0_i16).unwrap();
        }
        wav.finalize().unwrap();
        let config = crate::Configuration {
            executable: scratch.path().join("missing-whisper-cli"),
            model: Path::new("ggml-large-v3-turbo-q8_0.bin").to_owned(),
            language: None,
            prompt: None,
            runtime: crate::Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(5),
        };
        let mut progress = 0;
        let output = Transcriber::new(&config)
            .transcribe_offline_file(&path, &AtomicBool::new(false), false, &mut |value| {
                progress = value;
            })
            .unwrap();
        assert!(output.segments.is_empty());
        assert_eq!(output.model, "large-v3-turbo");
        assert!(output.backend.is_empty());
        assert_eq!(progress, 100);

        let cancelled = AtomicBool::new(true);
        let error = Transcriber::new(&config)
            .transcribe_offline_file(&path, &cancelled, false, &mut |_| {})
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn pauses_separate_utterances_without_dropping_a_quiet_short_turn() {
        assert_eq!(
            windows(&[(10, 0), (1, 1), (12, 0), (40, -1000), (23, 0)]),
            [
                Window {
                    start: 8 * FRAME,
                    owned_from: 8 * FRAME,
                    end: 13 * FRAME
                },
                Window {
                    start: 21 * FRAME,
                    owned_from: 21 * FRAME,
                    end: 65 * FRAME
                },
            ]
        );
    }

    #[test]
    fn bounded_windows_share_only_context_for_continuous_speech() {
        assert_eq!(
            windows(&[(130, 500)]),
            [
                Window {
                    start: 0,
                    owned_from: 0,
                    end: 120 * FRAME
                },
                Window {
                    start: 115 * FRAME,
                    owned_from: 120 * FRAME,
                    end: 130 * FRAME
                },
            ]
        );
    }

    #[test]
    fn a_quiet_noisy_pause_places_a_boundary_without_removing_audio() {
        assert_eq!(
            windows(&[(50, 1000), (10, 50), (50, -1000)]),
            [
                Window {
                    start: 0,
                    owned_from: 0,
                    end: 58 * FRAME
                },
                Window {
                    start: 56 * FRAME,
                    owned_from: 58 * FRAME,
                    end: 110 * FRAME
                },
            ]
        );
    }

    #[test]
    fn fading_room_tone_and_digital_silence_count_as_one_pause() {
        for gap in [[(2, 12), (3, 0)], [(3, 0), (2, 12)]] {
            let result = windows(&[(45, 600), gap[0], gap[1], (80, -600)]);
            assert_eq!(result.len(), 2);
            assert_eq!(result[0].end, 48 * FRAME);
            assert_eq!(result[1].owned_from, result[0].end);
            assert_eq!(result[1].start, 46 * FRAME);
            assert_eq!(result[1].end, 130 * FRAME);
        }
        assert_eq!(windows(&[(45, 600), (2, 12), (2, 0), (40, -600)]).len(), 1);
    }

    #[test]
    fn adjacent_windows_keep_absolute_time_and_remove_only_the_shared_prefix() {
        let chunk = |segments, language: &str| Transcript {
            segments,
            language: Some(language.into()),
            backend: "cpu".into(),
            initialized_ggml_backend: Some("cpu"),
            weights_file: "weights.bin".into(),
            model: "fixture".into(),
        };
        let segment = |text: &str, start_ms, end_ms| crate::Segment {
            text: text.into(),
            start_ms,
            end_ms,
        };
        let mut output = None;
        append(
            &mut output,
            chunk(
                vec![segment("We reviewed the design with Alex", 11_000, 12_000)],
                "en",
            ),
            Window {
                start: 0,
                owned_from: 0,
                end: 12 * RATE,
            },
        )
        .unwrap();
        append(
            &mut output,
            chunk(
                vec![
                    segment("with Alex yesterday", 0, 1_200),
                    segment("With Alex et le reste de l'équipe", 1_300, 2_500),
                ],
                "fr",
            ),
            Window {
                start: 115 * FRAME,
                owned_from: 12 * RATE,
                end: 14 * RATE,
            },
        )
        .unwrap();
        let output = output.unwrap();
        assert_eq!(output.language.as_deref(), Some("mixed"));
        assert_eq!(output.segments[1].start_ms, 12_000);
        assert_eq!(output.segments[1].end_ms, 12_700);
        assert_eq!(output.segments[1].text, "yesterday");
        assert_eq!(output.segments[2].text, "With Alex et le reste de l'équipe");
    }

    #[test]
    #[ignore = "requires a provisioned Whisper runtime, its model and the normalized bilingual pilot WAV"]
    fn real_whisper_redetects_language_across_pauses() {
        let setting = |name| std::path::PathBuf::from(std::env::var_os(name).expect(name));
        let pilot = WavReader::open(setting("SONAFOLIO_TEST_WAV")).unwrap();
        let spec = pilot.spec();
        assert_eq!(
            (spec.channels, spec.sample_rate, spec.bits_per_sample),
            (1, RATE, 16)
        );
        let samples = pilot
            .into_samples::<i16>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let split = (RATE * 4) as usize;
        let scratch = tempfile::tempdir().unwrap();
        let clip = scratch.path().join("french-then-english.wav");
        let expected =
            std::env::var("SONAFOLIO_TEST_EXPECT_BACKEND").expect("Set expected backend");
        let configuration = crate::Configuration {
            executable: setting("SONAFOLIO_TEST_WHISPER"),
            model: setting("SONAFOLIO_TEST_MODEL"),
            language: None,
            prompt: None,
            runtime: crate::Runtime::WhisperCpp {
                cpu_only: expected == "cpu",
            },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(120),
        };
        for (pause, tail, background) in [(7 * RATE, 0, false), (9 * FRAME, 6 * RATE, true)] {
            let mut wav = WavWriter::create(&clip, spec).unwrap();
            let mut state = 440_u32;
            for mut sample in samples[split..]
                .iter()
                .copied()
                .chain(std::iter::repeat_n(0, pause as usize))
                .chain(samples[..split].iter().copied())
                .chain(std::iter::repeat_n(0, tail as usize))
            {
                if background {
                    // Quiet background throughout the track, including its pauses.
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let noise = ((state >> 24) % 97) as i16 * 2 - 95;
                    sample = sample.saturating_add(noise);
                    if sample == 0 {
                        sample = 1;
                    }
                }
                wav.write_sample(sample).unwrap();
            }
            wav.finalize().unwrap();
            let mut last_percent = 0;
            let output = Transcriber::new(&configuration)
                .transcribe_offline_file(&clip, &AtomicBool::new(false), false, &mut |percent| {
                    assert!(percent >= last_percent);
                    last_percent = percent;
                })
                .unwrap();
            assert_eq!(output.backend, expected);
            assert_eq!(output.language.as_deref(), Some("mixed"), "{output:?}");
            assert_eq!(last_percent, 100);
            let switch = millis((samples.len() - split) as u32 + pause) - 400;
            let contains = |after_pause, cue: &str| {
                output.segments.iter().any(|segment| {
                    (segment.start_ms >= switch) == after_pause
                        && segment.text.to_lowercase().contains(cue)
                })
            };
            assert!(
                contains(false, "prototype") && contains(false, "jeudi"),
                "{output:?}"
            );
            assert!(
                contains(true, "pilot") && contains(true, "design"),
                "{output:?}"
            );
        }
    }
}
