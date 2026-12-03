use super::{
    AudioRetention, FinishedRecording, LocalIdentity, apply_vocabulary_prompt, store::SessionWriter,
};
use hound::{SampleFormat, WavReader};
use localscribe_capture::{AudioSource, CapturePacket, RemoteTarget};
use localscribe_notebook::vocabulary;
use localscribe_speech::Configuration;
use std::{
    fs,
    io::{self, Read},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant, SystemTime},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// Import PCM or IEEE float WAV into the same completed session format as a recording.
/// When split is selected, channel one becomes the microphone track and channel two the meeting track.
pub fn import_wav(
    library: &Path,
    path: &Path,
    split: bool,
    speech: Option<&Configuration>,
    cancelled: &AtomicBool,
) -> io::Result<FinishedRecording> {
    import_media(library, path, split, None, speech, cancelled)
}

/// Imports a local audio or video file and retains the original byte for byte.
pub fn import_media(
    library: &Path,
    path: &Path,
    split: bool,
    ffmpeg: Option<&Path>,
    speech: Option<&Configuration>,
    cancelled: &AtomicBool,
) -> io::Result<FinishedRecording> {
    import_media_into_collections(library, path, split, ffmpeg, speech, &[], cancelled)
}

/// A library import may also start inside existing collections, using their terms during inference.
pub fn import_media_into_collections(
    library: &Path,
    path: &Path,
    split: bool,
    ffmpeg: Option<&Path>,
    speech: Option<&Configuration>,
    collection_ids: &[String],
    cancelled: &AtomicBool,
) -> io::Result<FinishedRecording> {
    import_media_with_options(
        library,
        path,
        ImportOptions {
            split,
            ffmpeg,
            speech,
            collection_ids,
            retention: AudioRetention::Wav,
            identity: None,
            title: None,
            recorded_at: None,
        },
        cancelled,
    )
}

pub struct ImportOptions<'a> {
    pub split: bool,
    pub ffmpeg: Option<&'a Path>,
    pub speech: Option<&'a Configuration>,
    pub collection_ids: &'a [String],
    pub retention: AudioRetention,
    pub identity: Option<&'a LocalIdentity>,
    pub title: Option<&'a str>,
    pub recorded_at: Option<ImportDate>,
}

#[derive(Clone, Copy, Debug)]
pub struct ImportDate {
    pub instant: SystemTime,
    /// The user's explicit time-zone offset, or the system zone's offset at this instant.
    pub utc_offset_minutes: Option<i32>,
}

pub fn suggested_import_time(path: &Path, decoder: Option<&Path>) -> Option<SystemTime> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    decoder
        .and_then(|decoder| media_creation_time(path, decoder))
        .or_else(|| source_time(&metadata))
}

pub(crate) fn source_time(file: &fs::Metadata) -> Option<SystemTime> {
    [file.created().ok(), file.modified().ok()]
        .into_iter()
        .flatten()
        .min()
}

/// Keep the original media as evidence and apply the chosen retention to derived audio tracks.
pub fn import_media_with_options(
    library: &Path,
    path: &Path,
    options: ImportOptions<'_>,
    cancelled: &AtomicBool,
) -> io::Result<FinishedRecording> {
    let ImportOptions {
        split,
        ffmpeg,
        speech,
        collection_ids,
        retention,
        identity,
        title,
        recorded_at,
    } = options;
    if retention == AudioRetention::TranscriptOnly && speech.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a transcription model for a transcript-only import.",
        ));
    }
    let format = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let demuxer = match format.as_str() {
        "wav" => None,
        "flac" => Some("flac"),
        "mp3" => Some("mp3"),
        "m4a" | "m4v" | "mp4" | "mov" => Some("mov"),
        "aac" => Some("aac"),
        "wma" | "wmv" => Some("asf"),
        "mkv" | "webm" => Some("matroska"),
        "ogg" => Some("ogg"),
        "avi" => Some("avi"),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Unsupported media file extension.",
            ));
        }
    };
    let decoder_for_metadata = ffmpeg;
    let ffmpeg = match demuxer {
        Some(demuxer) => Some((
            ffmpeg.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "Choose an FFmpeg executable for this file.",
                )
            })?,
            demuxer,
        )),
        None => None,
    };
    let collections = vocabulary::collections(library, collection_ids);
    let selected = collections.iter().map(|matter| matter.id.clone()).collect();
    let mut store = SessionWriter::new_import(
        library,
        split,
        selected,
        retention,
        identity.cloned().unwrap_or_default(),
    )?;
    store.set_remote(RemoteTarget::None, None, false);
    let speech = speech.cloned().map(|mut config| {
        apply_vocabulary_prompt(&mut config, &vocabulary::local_vocabulary(), &collections);
        config
    });
    let stage = store.stage.clone();
    let result = (|| {
        cancel_if_requested(cancelled)?;
        let (copy, file_time) = store.copy_import_source(path, &format, cancelled)?;
        let decoded = store.audio_work_dir().join("decoded.wav");
        let wave = if let Some((ffmpeg, demuxer)) = ffmpeg {
            convert_to_wave(ffmpeg, demuxer, &copy, &decoded, cancelled)?;
            &decoded
        } else {
            &copy
        };
        let mut reader = WavReader::open(wave).map_err(io::Error::other)?;
        let spec = reader.spec();
        if !(8_000..=384_000).contains(&spec.sample_rate) || !(1..=16).contains(&spec.channels) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unsupported WAV format.",
            ));
        }
        if !matches!(
            (spec.sample_format, spec.bits_per_sample),
            (SampleFormat::Int, 8 | 16 | 24 | 32) | (SampleFormat::Float, 32)
        ) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unsupported WAV sample format.",
            ));
        }
        if split && spec.channels != 2 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Separate tracks require a two-channel WAV file.",
            ));
        }
        let frames = match spec.sample_format {
            SampleFormat::Float => {
                decode(reader.samples::<f32>(), spec, split, &mut store, cancelled)?
            }
            SampleFormat::Int => {
                let divisor = (1_u64 << (spec.bits_per_sample - 1)) as f32;
                decode(
                    reader
                        .samples::<i32>()
                        .map(|value| value.map(|sample| sample as f32 / divisor)),
                    spec,
                    split,
                    &mut store,
                    cancelled,
                )?
            }
        };
        drop(reader);
        if ffmpeg.is_some() {
            std::fs::remove_file(decoded)?;
        }
        if frames == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The file contains no audio.",
            ));
        }
        cancel_if_requested(cancelled)?;
        let title = title
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .or_else(|| path.file_stem().and_then(|value| value.to_str()))
            .unwrap_or("Imported recording");
        let recorded_at = recorded_at.or_else(|| {
            let instant = decoder_for_metadata
                .and_then(|decoder| media_creation_time(&copy, decoder))
                .or(file_time)?;
            Some(ImportDate {
                instant,
                utc_offset_minutes: None,
            })
        });
        cancel_if_requested(cancelled)?;
        store.mark_import(&format, title, recorded_at, spec, frames, split)?;
        store.finish(
            at(frames, spec.sample_rate),
            speech.as_ref(),
            cancelled,
            || {},
        )
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(stage);
    }
    result
}

fn media_creation_time(path: &Path, decoder: &Path) -> Option<SystemTime> {
    let executable = decoder.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    if !executable.is_file() {
        return None;
    }
    const LIMIT: u64 = 16 * 1024;
    let output = tempfile::NamedTempFile::new().ok()?;
    let mut command = Command::new(executable);
    command
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-show_entries",
            "format_tags=creation_time:stream_tags=creation_time",
            "-of",
            "json",
            "-i",
        ])
        .arg(path)
        .env_remove("FFREPORT")
        .stdin(Stdio::null())
        .stdout(Stdio::from(output.reopen().ok()?))
        .stderr(Stdio::null());
    hide_media_process(&mut command);
    let mut child = command.spawn().ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None)
                if started.elapsed() < Duration::from_secs(4)
                    && output
                        .as_file()
                        .metadata()
                        .is_ok_and(|info| info.len() <= LIMIT) =>
            {
                thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut bytes = Vec::new();
    output
        .reopen()
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    let metadata = serde_json::from_slice(&bytes).ok()?;
    embedded_creation_time(&metadata)
}

fn embedded_creation_time(metadata: &serde_json::Value) -> Option<SystemTime> {
    let parse = |entry: &serde_json::Value| {
        OffsetDateTime::parse(entry["tags"]["creation_time"].as_str()?, &Rfc3339).ok()
    };
    parse(&metadata["format"])
        .or_else(|| metadata["streams"].as_array()?.iter().find_map(parse))
        .map(SystemTime::from)
}

fn hide_media_process(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

fn convert_to_wave(
    executable: &Path,
    demuxer: &str,
    source: &Path,
    target: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let mut command = Command::new(executable);
    command
        .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-xerror"])
        .args([
            "-protocol_whitelist",
            "file,pipe",
            "-format_whitelist",
            demuxer,
            "-f",
            demuxer,
            "-i",
        ])
        .arg(source)
        .args([
            "-map",
            "0:a:0",
            "-vn",
            "-sn",
            "-dn",
            "-c:a",
            "pcm_s16le",
            "-f",
            "wav",
            "-n",
        ])
        .arg(target)
        .env_remove("FFREPORT")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_media_process(&mut command);
    let mut child = command.spawn()?;
    let start = Instant::now();
    loop {
        let outcome = cancel_if_requested(cancelled).and_then(|()| child.try_wait());
        match outcome {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(io::Error::other(format!(
                    "FFmpeg could not decode the audio ({status})."
                )));
            }
            Ok(None) if start.elapsed() < Duration::from_secs(30 * 60) => {
                thread::sleep(Duration::from_millis(50));
            }
            other => {
                let _ = child.kill();
                let _ = child.wait();
                let error = other.err().unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::TimedOut, "Media decoding timed out.")
                });
                return Err(error);
            }
        }
    }
}

fn decode(
    samples: impl Iterator<Item = hound::Result<f32>>,
    spec: hound::WavSpec,
    split: bool,
    store: &mut SessionWriter,
    cancelled: &AtomicBool,
) -> io::Result<u64> {
    let channels = usize::from(spec.channels);
    let chunk = spec.sample_rate as usize / 25;
    let mut microphone = Vec::with_capacity(chunk);
    let mut meeting = Vec::with_capacity(if split { chunk } else { 0 });
    let mut frames = 0;
    let mut input = samples;
    loop {
        let first = frames;
        for _ in 0..chunk {
            let Some(sample) = input.next() else {
                break;
            };
            let mut primary = sample.map_err(io::Error::other)?;
            if split {
                meeting.push(next_channel(&mut input)?);
            } else {
                for _ in 1..channels {
                    primary += next_channel(&mut input)?;
                }
                primary /= channels as f32;
            }
            microphone.push(primary);
            frames += 1;
        }
        if frames == first {
            break;
        }
        cancel_if_requested(cancelled)?;
        let elapsed = at(first, spec.sample_rate);
        for (source, samples) in [
            (AudioSource::Microphone, &mut microphone),
            (AudioSource::System, &mut meeting),
        ] {
            if samples.is_empty() {
                continue;
            }
            store.append(
                CapturePacket {
                    source,
                    elapsed,
                    sample_rate: spec.sample_rate,
                    samples: std::mem::take(samples),
                },
                Duration::ZERO,
            )?;
        }
    }
    Ok(frames)
}

fn next_channel(input: &mut impl Iterator<Item = hound::Result<f32>>) -> io::Result<f32> {
    input
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "Incomplete WAV sample frame"))?
        .map_err(io::Error::other)
}
fn at(frames: u64, rate: u32) -> Duration {
    Duration::from_secs(frames / u64::from(rate))
        + Duration::from_nanos(frames % u64::from(rate) * 1_000_000_000 / u64::from(rate))
}
fn cancel_if_requested(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Import cancelled.",
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hound::{WavSpec, WavWriter};
    use localscribe_notebook::{
        Notebook,
        matters::{self, MatterDetails},
    };
    use serde_json::{Value, json};
    use std::{fs, path::PathBuf};

    #[test]
    fn keeps_an_explicit_import_title_date_and_offset() {
        let root = tempfile::tempdir().unwrap();
        let waveform = root.path().join("source.wav");
        let mut writer = WavWriter::create(
            &waveform,
            WavSpec {
                channels: 1,
                sample_rate: 16_000,
                bits_per_sample: 16,
                sample_format: SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..1600 {
            writer.write_sample(70_i16).unwrap();
        }
        writer.finalize().unwrap();
        let utc = OffsetDateTime::parse("2026-03-16T13:15:00Z", &Rfc3339).unwrap();
        let finished = import_media_with_options(
            root.path(),
            &waveform,
            ImportOptions {
                split: false,
                ffmpeg: None,
                speech: None,
                collection_ids: &[],
                retention: AudioRetention::Wav,
                identity: None,
                title: Some(" Réunion archivée "),
                recorded_at: Some(ImportDate {
                    instant: utc.into(),
                    utc_offset_minutes: Some(-210),
                }),
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        let book = Notebook::open(&finished.path).unwrap();
        assert_eq!(book.title, "Réunion archivée");
        assert_eq!(book.utc_offset_minutes, -210);
        let descriptor: Value =
            serde_json::from_slice(&fs::read(finished.path.join("session.json")).unwrap()).unwrap();
        assert_eq!(descriptor["startedAtUtc"], "2026-03-16T13:15:00Z");
        assert_eq!(descriptor["endedAtUtc"], "2026-03-16T13:15:00.1Z");
        assert_eq!(descriptor["utcOffsetMinutes"], -210);
        assert_eq!(
            fs::read(finished.path.join("source/original.wav")).unwrap(),
            fs::read(&waveform).unwrap()
        );
    }

    #[test]
    fn prefers_a_valid_container_date_then_falls_back_to_stream_tags() {
        let metadata = json!({"format":{"tags":{"creation_time":"2026-02-12T23:15:00Z"}},"streams":[{"tags":{"creation_time":"2026-01-12T23:15:00Z"}}]});
        let expected = OffsetDateTime::parse("2026-02-12T23:15:00Z", &Rfc3339).unwrap();
        assert_eq!(embedded_creation_time(&metadata), Some(expected.into()));
        let fallback = json!({"format":{"tags":{"creation_time":"invalid"}},"streams":[{}, {"tags":{"creation_time":"2026-01-12T23:15:00Z"}}]});
        let expected = OffsetDateTime::parse("2026-01-12T23:15:00Z", &Rfc3339).unwrap();
        assert_eq!(embedded_creation_time(&fallback), Some(expected.into()));
        assert_eq!(embedded_creation_time(&json!({"format":{"tags":{}}})), None);
    }

    #[test]
    fn stereo_import_retains_the_original_and_separates_tracks() {
        let root = tempfile::tempdir().unwrap();
        let wav = root.path().join("Meeting.wav");
        let mut writer = WavWriter::create(
            &wav,
            WavSpec {
                channels: 2,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..4_800 {
            writer.write_sample(12000i16).unwrap();
            writer.write_sample(-8000i16).unwrap();
        }
        writer.finalize().unwrap();
        let collection = matters::create(
            root.path(),
            &MatterDetails {
                name: "Boréalys".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let result = import_media_into_collections(
            root.path(),
            &wav,
            true,
            None,
            None,
            std::slice::from_ref(&collection.id),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            fs::read(&wav).unwrap(),
            fs::read(result.path.join("source/original.wav")).unwrap()
        );
        let book = Notebook::open(&result.path).unwrap();
        assert_eq!(book.title, "Meeting");
        assert_eq!(book.matter_ids, [collection.id]);
        assert_eq!(
            matters::list(root.path()).unwrap().matters[0].session_count,
            1
        );
        assert_eq!(book.audio.len(), 2);
        let mut left = WavReader::open(&book.audio[0]).unwrap();
        let mut right = WavReader::open(&book.audio[1]).unwrap();
        assert_eq!(left.duration(), 1_600);
        assert_eq!(right.duration(), left.duration());
        assert!(left.samples::<i16>().next().unwrap().unwrap() > 0);
        assert!(right.samples::<i16>().next().unwrap().unwrap() < 0);
        let session: Value =
            serde_json::from_slice(&fs::read(result.path.join("session.json")).unwrap()).unwrap();
        assert_eq!(session["origin"], "imported");
        assert_eq!(session["importedSource"]["channelMapping"], "split");
        assert_eq!(session["importedSource"]["decodedDurationMs"], 100);
    }

    #[test]
    #[ignore = "requires provisioned Whisper weights, executable, and public audio fixture"]
    fn real_whisper_import() {
        let input = |key| PathBuf::from(std::env::var_os(key).expect(key));
        let options = Configuration {
            executable: input("LOCALSCRIBE_TEST_WHISPER"),
            model: input("LOCALSCRIBE_TEST_MODEL"),
            language: Some("fr".into()),
            prompt: None,
            runtime: localscribe_speech::Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(90),
        };
        let root = input("LOCALSCRIBE_TEST_LIBRARY");
        let finished = import_wav(
            &root,
            &input("LOCALSCRIBE_TEST_WAV"),
            false,
            Some(&options),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(finished.speech_failure, None);
        let book = Notebook::open(&finished.path).unwrap();
        assert!(
            book.transcript
                .iter()
                .any(|row| row.label != "Recording event" && !row.text.is_empty())
        );
        println!("{}", finished.path.display());
    }

    #[test]
    #[ignore = "requires FFmpeg and a local media fixture"]
    fn real_media_import() {
        let input = |key| PathBuf::from(std::env::var_os(key).expect(key));
        let root = input("LOCALSCRIBE_TEST_LIBRARY");
        let path = input("LOCALSCRIBE_TEST_MEDIA");
        let ffmpeg = input("LOCALSCRIBE_TEST_FFMPEG");
        let finished = import_media(
            &root,
            &path,
            false,
            Some(&ffmpeg),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
        let extension = path
            .extension()
            .unwrap()
            .to_string_lossy()
            .to_ascii_lowercase();
        let retained = finished.path.join(format!("source/original.{extension}"));
        assert_eq!(fs::read(retained).unwrap(), fs::read(&path).unwrap());
        assert!(!finished.path.join("decoded.wav").exists());
        let book = Notebook::open(&finished.path).unwrap();
        assert_eq!(book.audio.len(), 1);
        assert!(WavReader::open(&book.audio[0]).unwrap().duration() > 0);
    }
}
