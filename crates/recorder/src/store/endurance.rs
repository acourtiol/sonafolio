use super::*;
use crate::live::CaptionStatus;
use sonafolio_notebook::Notebook;
use sonafolio_speech::Runtime;
use std::{collections::BTreeSet, env, thread};

const TICK_MS: u64 = 100;
const SAMPLES_PER_TICK: usize = SAMPLE_RATE as usize / 10;
const TICKS_PER_MINUTE: usize = 600;
const LOCAL_TURNS: [usize; 5] = [20, 120, 240, 390, 510];
const REMOTE_TURNS: [usize; 5] = [70, 170, 280, 400, 520];

fn setting(name: &str) -> PathBuf {
    PathBuf::from(env::var_os(name).unwrap_or_else(|| panic!("Set {name}")))
}

fn configuration() -> Configuration {
    Configuration {
        executable: setting("SONAFOLIO_TEST_WHISPER"),
        model: setting("SONAFOLIO_TEST_MODEL"),
        language: None,
        prompt: None,
        runtime: Runtime::WhisperCpp {
            cpu_only: env::var_os("SONAFOLIO_TEST_CPU_ONLY").is_some(),
        },
        fallbacks: Vec::new(),
        timeout: Duration::from_secs(60 * 45),
    }
}

fn read_cues(scene: &Path) -> Vec<Vec<f32>> {
    (0..8)
        .map(|index| {
            let mut reader =
                hound::WavReader::open(scene.join(format!("cue-{index}.wav"))).unwrap();
            let spec = reader.spec();
            assert_eq!(spec.sample_rate, SAMPLE_RATE);
            assert_eq!(spec.channels, 1);
            assert_eq!(spec.bits_per_sample, 16);
            let samples: Vec<_> = reader
                .samples::<i16>()
                .map(|sample| f32::from(sample.unwrap()) / 32768.0)
                .collect();
            assert!((SAMPLE_RATE as usize..SAMPLE_RATE as usize * 8).contains(&samples.len()));
            samples
        })
        .collect()
}

fn quiet_minute(minute: usize) -> bool {
    minute % 10 == 9
}

fn frame(cues: &[Vec<f32>], track: usize, minute: usize, at: usize) -> Vec<f32> {
    let turns = if track == 0 {
        LOCAL_TURNS
    } else {
        REMOTE_TURNS
    };
    if !quiet_minute(minute)
        && let Some((turn, start)) = turns
            .iter()
            .enumerate()
            .rev()
            .find(|(_, start)| at >= **start)
    {
        let clip = &cues[(minute + turn + 3 * track) % cues.len()];
        let offset = (at - start) * SAMPLES_PER_TICK;
        if offset < clip.len() {
            let mut frame = clip[offset..clip.len().min(offset + SAMPLES_PER_TICK)].to_vec();
            frame.resize(SAMPLES_PER_TICK, 0.0);
            return frame;
        }
    }
    vec![0.0; SAMPLES_PER_TICK]
}

#[test]
#[ignore = "runs 62 real minutes with public synthetic audio and a provisioned speech runtime"]
fn mock_live_capture_endurance() {
    use std::io::Write;

    let root = setting("SONAFOLIO_ENDURANCE_DIR");
    let cues = read_cues(&root);
    let minutes = env::var("SONAFOLIO_ENDURANCE_MINUTES")
        .map(|value| value.parse::<usize>().expect("Duration must be an integer"))
        .unwrap_or(62);
    assert!((1..=90).contains(&minutes));
    let config = configuration();
    let (live, feed) = LiveCaptions::start(config.clone()).unwrap();
    let mut writer = SessionWriter::new_with_retention(
        &root,
        true,
        Vec::new(),
        AudioRetention::Flac,
        None,
        LocalIdentity::default(),
    )
    .unwrap();
    writer.set_remote(
        RemoteTarget::System,
        Some("Synthetic meeting".into()),
        false,
    );
    writer.live = Some(live);
    let mut log = BufWriter::new(File::create(root.join("endurance.ndjson")).unwrap());
    let emit = |log: &mut BufWriter<File>, event: Value| {
        writeln!(log, "{event}").unwrap();
        log.flush().unwrap();
    };
    let started = Instant::now();
    emit(
        &mut log,
        json!({"event": "start", "target_minutes": minutes}),
    );
    let mut observed = [BTreeSet::new(), BTreeSet::new()];
    let mut silence_captions = BTreeSet::new();
    let mut max_pending = 0;
    let mut max_tick_late_us = 0;
    let mut degraded_seen = false;
    for tick in 0..minutes * TICKS_PER_MINUTE {
        let elapsed = Duration::from_millis(tick as u64 * TICK_MS);
        thread::sleep(elapsed.saturating_sub(started.elapsed()));
        max_tick_late_us =
            max_tick_late_us.max(started.elapsed().saturating_sub(elapsed).as_micros());
        let minute = tick / TICKS_PER_MINUTE;
        let within = tick % TICKS_PER_MINUTE;
        for (track, source) in [AudioSource::Microphone, AudioSource::System]
            .into_iter()
            .enumerate()
        {
            // Simulate one brief meeting-track disconnect in each ten-minute block.
            if track == 1 && minute % 10 == 5 && (354..369).contains(&within) {
                continue;
            }
            writer
                .append(
                    CapturePacket {
                        source,
                        elapsed,
                        sample_rate: SAMPLE_RATE,
                        samples: frame(&cues, track, minute, within),
                    },
                    Duration::ZERO,
                )
                .unwrap();
        }
        if within.is_multiple_of(10) {
            let state = feed.snapshot();
            max_pending = max_pending.max(state.pending_windows);
            degraded_seen |= state.status == CaptionStatus::Degraded;
            for caption in state.captions {
                let source = usize::from(caption.source == CaptionSource::Meeting);
                let caption_minute = (caption.start_ms / 60_000) as usize;
                observed[source].insert(caption_minute);
                if quiet_minute(caption_minute) {
                    silence_captions.insert((source, caption.start_ms, caption.end_ms));
                }
            }
            if within.is_multiple_of(300) {
                assert!(writer.checkpoint(elapsed).unwrap().is_none());
            }
            if within == 0 {
                emit(
                    &mut log,
                    json!({"event": "heartbeat", "minute": minute, "pending": state.pending_windows,
                           "drops": state.dropped_windows, "degraded": degraded_seen,
                           "seen_per_track": [observed[0].len(), observed[1].len()]}),
                );
            }
        }
    }
    let elapsed = Duration::from_secs(minutes as u64 * 60);
    thread::sleep(elapsed.saturating_sub(started.elapsed()));
    let state = feed.snapshot();
    emit(
        &mut log,
        json!({"event": "capture_finished", "capture_elapsed_ms": started.elapsed().as_millis(),
               "drops": state.dropped_windows, "max_pending": max_pending,
               "max_tick_late_us": max_tick_late_us, "degraded": degraded_seen,
               "silence_captions": silence_captions.len()}),
    );
    let finalized = writer
        .finish(elapsed, Some(&config), &AtomicBool::new(false), || {})
        .unwrap();
    let notebook = Notebook::open(&finalized.path).unwrap();
    let actual_backend: Value =
        serde_json::from_slice(&fs::read(finalized.path.join("session.json")).unwrap()).unwrap();
    let last = |source: &str| {
        notebook
            .transcript
            .iter()
            .filter(|row| row.source == source && !row.marker)
            .map(|row| row.end_ms)
            .max()
    };
    let missing_live: Vec<_> = observed
        .iter()
        .map(|track| {
            (0..minutes)
                .filter(|minute| !quiet_minute(*minute) && !track.contains(minute))
                .collect::<Vec<_>>()
        })
        .collect();
    emit(
        &mut log,
        json!({"event": "notebook_reopened", "duration_ms": notebook.duration_ms,
               "retained_tracks": notebook.audio.len(), "last_ms": [last("Local"), last("Remote")],
               "backend": actual_backend["backend"], "language": actual_backend["language"],
               "caption_rows": notebook.transcript.len(), "missing_live_minutes": missing_live,
               "speech_failure": finalized.speech_failure.is_some()}),
    );
    assert_eq!(notebook.audio.len(), 2);
    for (wav, flac) in TRACK_FILES {
        assert!(finalized.path.join(flac).is_file());
        assert!(!finalized.path.join(wav).exists());
    }
    assert_eq!(notebook.duration_ms, elapsed.as_millis() as u64);
    assert_eq!(finalized.speech_failure, None);
    assert_eq!(state.dropped_windows, 0);
    assert!(!degraded_seen, "Live captions reached a degraded state");
    assert!(
        silence_captions.is_empty(),
        "Captions appeared in the known silent intervals"
    );
    assert!(missing_live.iter().all(Vec::is_empty), "{missing_live:?}");
}

#[test]
#[ignore = "re-transcribes both tracks from a completed synthetic endurance notebook"]
fn mock_capture_flac_retranscription() {
    let source = setting("SONAFOLIO_ENDURANCE_REPLAY_SOURCE");
    let root = setting("SONAFOLIO_ENDURANCE_DIR");
    let destination = root.join("flac-replay");
    fs::create_dir(&destination).unwrap();
    for name in ["session.json", "meta.json", "transcript.jsonl"] {
        fs::copy(source.join(name), destination.join(name)).unwrap();
    }
    let started = Instant::now();
    for (wav, flac) in TRACK_FILES {
        if source.join(flac).is_file() {
            fs::copy(source.join(flac), destination.join(flac)).unwrap();
        } else {
            encode_wav(&source.join(wav), &destination.join(flac)).unwrap();
        }
    }
    let flac_preparation_ms = started.elapsed().as_millis();
    println!("Prepared both FLAC tracks in {flac_preparation_ms} ms");
    let mut last_percent = 0;
    let version = crate::retranscribe::retranscribe_with_progress(
        &destination,
        &configuration(),
        &AtomicBool::new(false),
        |progress| {
            if let Some(percent) = progress
                .percent
                .filter(|percent| *percent >= last_percent + 10 || *percent == 100)
            {
                println!("Offline transcription {percent}%");
                last_percent = percent;
            }
        },
    )
    .unwrap();
    let notebook = Notebook::open_version(&destination, &version.version).unwrap();
    let expected = env::var("SONAFOLIO_TEST_EXPECT_BACKEND").expect("Set expected backend");
    assert_eq!(notebook.backend, expected);
    assert_eq!(notebook.audio.len(), 2);
    assert!(
        notebook
            .audio
            .iter()
            .all(|path| path.extension().is_some_and(|ext| ext == "flac"))
    );
    println!(
        "{}",
        json!({"backend": notebook.backend, "duration_ms": notebook.duration_ms,
               "elapsed_ms": started.elapsed().as_millis(), "flac_preparation_ms": flac_preparation_ms,
               "transcript_rows": notebook.transcript.len(), "warning": version.warning.is_some()})
    );
}
