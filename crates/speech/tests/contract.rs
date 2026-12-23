use sonafolio_speech::{Configuration, Runtime, transcribe, transcribe_wav_bytes_with_cancel};
use std::{fs, path::PathBuf, sync::atomic::AtomicBool, time::Duration};

#[cfg(unix)]
mod synthetic {
    use super::*;
    use sonafolio_speech::transcribe_with_cancel;
    use std::{io, os::unix::fs::PermissionsExt, sync::Mutex};

    // Keep one fixture's fork from inheriting another fixture's open script writer.
    static CLI_TESTS: Mutex<()> = Mutex::new(());

    fn fixture(script: &str) -> (tempfile::TempDir, Configuration) {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("whisper-cli");
        fs::write(&executable, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let config = Configuration {
            executable,
            model: PathBuf::from("ggml-model-q5.bin"),
            language: Some("fr".into()),
            prompt: None,
            runtime: Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            // Leave room for cold process startup on busy hosts. The deadline
            // test sets its own short timeout.
            timeout: Duration::from_secs(15),
        };
        (dir, config)
    }

    #[test]
    fn forwards_cli_arguments_and_reads_timed_segments() {
        let _fixture_gate = CLI_TESTS.lock().unwrap();
        let (_dir, config) = fixture(
            r#"while [ "$#" -gt 0 ]; do if [ "$1" = "-of" ]; then out="$2"; shift; fi; shift; done
printf '%s' '{"result":{"language":"fr"},"transcription":[{"offsets":{"from":12,"to":2400},"text":"Bonjour"}]}' > "$out.json""#,
        );
        let transcript = transcribe(&config, &PathBuf::from("recording.wav")).unwrap();
        assert_eq!(transcript.segments[0].start_ms, 12);
        assert_eq!(transcript.segments[0].end_ms, 2400);
        assert_eq!(transcript.segments[0].text, "Bonjour");
        assert_eq!(transcript.language.as_deref(), Some("fr"));
        assert_eq!(transcript.backend, "cpu");
        assert_eq!(transcript.weights_file, "ggml-model-q5.bin");
    }

    #[test]
    fn padded_model_timestamps_stop_at_the_end_of_the_source_wav() {
        let _fixture_gate = CLI_TESTS.lock().unwrap();
        let (dir, config) = fixture(
            r#"while [ "$#" -gt 0 ]; do if [ "$1" = "-of" ]; then out="$2"; shift; fi; shift; done
cat >/dev/null
printf '%s' '{"transcription":[{"offsets":{"from":12,"to":30000},"text":"Bonjour"},{"offsets":{"from":12000,"to":30000},"text":"padding"}]}' > "$out.json""#,
        );
        let path = dir.path().join("short.wav");
        let mut writer = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..1600 {
            writer.write_sample(0i16).unwrap();
        }
        writer.finalize().unwrap();
        for result in [
            transcribe(&config, &path).unwrap(),
            transcribe_wav_bytes_with_cancel(
                &config,
                fs::read(&path).unwrap(),
                &AtomicBool::new(false),
            )
            .unwrap(),
        ] {
            assert_eq!(result.segments.len(), 1);
            assert_eq!(
                (result.segments[0].start_ms, result.segments[0].end_ms),
                (12, 100)
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn offline_batches_keep_time_and_retry_incomplete_output_without_duplicates() {
        let _fixture_gate = CLI_TESTS.lock().unwrap();
        let (dir, mut config) = fixture(
            r#"
root=$(dirname "$0")
echo start >> "$root/calls"
while [ "$#" -gt 0 ]; do
    if [ "$1" = "-of" ]; then
        shift
        printf '%s' '{"transcription":[{"offsets":{"from":0,"to":30000},"text":"hello"}]}' > "$1.json"
        if [ -f "$root/single" ]; then exit 0; fi
    fi
    shift
done
"#,
        );
        config.language = None;
        let path = dir.path().join("turns.wav");
        let mut writer = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..5 {
            for _ in 0..48_000 {
                writer.write_sample(1000i16).unwrap();
            }
            for _ in 0..8_000 {
                writer.write_sample(0i16).unwrap();
            }
        }
        writer.finalize().unwrap();
        let calls = dir.path().join("calls");
        for expected in [2, 6] {
            fs::write(&calls, "").unwrap();
            let mut progress = Vec::new();
            let result = sonafolio_speech::Transcriber::new(&config)
                .transcribe_offline_file(&path, &AtomicBool::new(false), false, &mut |pct| {
                    progress.push(pct)
                })
                .unwrap();
            assert_eq!(
                fs::read_to_string(&calls).unwrap().lines().count(),
                expected
            );
            assert_eq!(result.segments.len(), 5);
            assert_eq!(result.segments[0].end_ms, 3200);
            assert_eq!(result.segments[4].start_ms, 13800);
            assert_eq!(progress.last(), Some(&100));
            assert!(progress.is_sorted());
            fs::write(dir.path().join("single"), "").unwrap();
        }
    }

    #[test]
    fn timeout_and_pre_cancel_return_clear_errors() {
        let _fixture_gate = CLI_TESTS.lock().unwrap();
        let (_dir, mut config) = fixture("exec sleep 5");
        config.timeout = Duration::from_millis(60);
        assert_eq!(
            transcribe(&config, &PathBuf::from("recording.wav"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(
            transcribe_with_cancel(
                &config,
                &PathBuf::from("recording.wav"),
                &AtomicBool::new(true)
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(
            transcribe_wav_bytes_with_cancel(
                &config,
                vec![0; 1024 * 1024],
                &AtomicBool::new(false)
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn sends_transcript_only_audio_to_the_helper_over_stdin() {
        let _fixture_gate = CLI_TESTS.lock().unwrap();
        let (_dir, config) = fixture(
            r#"set -eu
while [ "$#" -gt 0 ]; do
    case "$1" in -f) input="$2"; shift;; -of) out="$2"; shift;; esac
    shift
done
[ "$input" = - ]
[ "$(wc -c)" -eq 100000 ]
printf '%s' '{"transcription":[{"offsets":{"from":0,"to":100},"text":"Bonjour"}]}' > "$out.json""#,
        );
        let transcript =
            transcribe_wav_bytes_with_cancel(&config, vec![1; 100_000], &AtomicBool::new(false))
                .unwrap();
        assert_eq!(transcript.segments[0].text, "Bonjour");
    }

    #[test]
    fn reports_the_selected_backend_and_retries_once_on_cpu() {
        let _fixture_gate = CLI_TESTS.lock().unwrap();
        let (_package, mut accelerated) = fixture(
            r#"
        case "$*" in *-ng*) exit 7 ;; esac
        printf '%s\n' 'whisper_backend_init_gpu: using Vulkan0 backend' >&2
        while [ "$#" -gt 0 ]; do if [ "$1" = "-of" ]; then out="$2"; shift; fi; shift; done
        printf '%s' '{"transcription":[]}' > "$out.json"
    "#,
        );
        accelerated.runtime = Runtime::WhisperCpp { cpu_only: false };
        let result = transcribe(&accelerated, &PathBuf::from("recording.wav")).unwrap();
        assert_eq!(result.backend, "vulkan");

        let (_failure, mut unavailable) = fixture("exit 2");
        let (_package, cpu) = fixture(
            r#"
        case "$*" in *-ng*) ;; *) exit 8 ;; esac
        case "$*" in *"-l ja"*) ;; *) exit 9 ;; esac
        while [ "$#" -gt 0 ]; do if [ "$1" = "-of" ]; then out="$2"; shift; fi; shift; done
        printf '%s' '{"transcription":[]}' > "$out.json"
    "#,
        );
        unavailable.language = Some("ja".into());
        unavailable.runtime = Runtime::WhisperCpp { cpu_only: false };
        unavailable.fallbacks = vec![sonafolio_speech::RuntimeFallback {
            executable: cpu.executable,
            cpu_only: true,
        }];
        let result = transcribe(&unavailable, &PathBuf::from("recording.wav")).unwrap();
        assert_eq!(result.backend, "cpu");
        let (_second, second) = fixture("exit 2");
        let (_third, third) = fixture("exit 2");
        for candidate in [second, third] {
            unavailable.fallbacks.insert(
                0,
                sonafolio_speech::RuntimeFallback {
                    executable: candidate.executable,
                    cpu_only: false,
                },
            );
        }
        let result = transcribe(&unavailable, &PathBuf::from("recording.wav")).unwrap();
        assert_eq!(result.backend, "cpu");
        unavailable.fallbacks.insert(
            0,
            sonafolio_speech::RuntimeFallback {
                executable: accelerated.executable,
                cpu_only: false,
            },
        );
        let result = transcribe(&unavailable, &PathBuf::from("recording.wav")).unwrap();
        assert_eq!(result.backend, "vulkan");
    }

    #[test]
    fn a_successful_fallback_skips_the_failed_helper_for_the_rest_of_the_session() {
        let _fixture_gate = CLI_TESTS.lock().unwrap();
        let (_primary, mut config) = fixture(r#"echo start >> "$0.calls"; exit 2"#);
        let (_gpu, gpu) = fixture(
            r#"if [ -f "$0.used" ]; then exit 2; fi
touch "$0.used"
while [ "$#" -gt 0 ]; do if [ "$1" = "-of" ]; then out="$2"; shift; fi; shift; done
echo 'whisper_backend_init_gpu: using Vulkan0 backend' >&2
printf '%s' '{"transcription":[]}' > "$out.json""#,
        );
        let (_cpu, cpu) = fixture(
            r#"while [ "$#" -gt 0 ]; do if [ "$1" = "-of" ]; then out="$2"; shift; fi; shift; done
printf '%s' '{"transcription":[]}' > "$out.json""#,
        );
        config.runtime = Runtime::WhisperCpp { cpu_only: false };
        config.fallbacks = vec![
            sonafolio_speech::RuntimeFallback {
                executable: gpu.executable,
                cpu_only: false,
            },
            sonafolio_speech::RuntimeFallback {
                executable: cpu.executable,
                cpu_only: true,
            },
        ];
        let mut transcriber = sonafolio_speech::Transcriber::new(&config);
        for expected in ["vulkan", "cpu", "cpu"] {
            let result = transcriber
                .transcribe_file(&PathBuf::from("recording.wav"), &AtomicBool::new(false))
                .unwrap();
            assert_eq!(result.backend, expected);
        }
        assert_eq!(
            fs::read_to_string(config.executable.with_extension("calls")).unwrap(),
            "start\n",
        );
    }

    #[test]
    fn fastflowlm_failure_retries_with_the_selected_ggml_weights() {
        let _fixture_gate = CLI_TESTS.lock().unwrap();
        let (dir, mut config) = fixture("exit 2");
        let (_cpu, cpu) = fixture(
            r#"set -eu
while [ "$#" -gt 0 ]; do
    case "$1" in -m) model="$2"; shift;; -of) out="$2"; shift;; esac
    shift
done
[ "$model" = ggml-large-v3-turbo-q5_0.bin ]
printf '%s' '{"transcription":[{"offsets":{"from":0,"to":100},"text":"Bonjour"}]}' > "$out.json""#,
        );
        config.model = dir.path().join("missing-native-fastflowlm-model");
        config.runtime = Runtime::FastFlowLmWhisper {
            fallback_model: Some("ggml-large-v3-turbo-q5_0.bin".into()),
        };
        config.fallbacks = vec![sonafolio_speech::RuntimeFallback {
            executable: cpu.executable,
            cpu_only: true,
        }];
        let transcript = transcribe(&config, &PathBuf::from("recording.wav")).unwrap();
        assert_eq!(transcript.backend, "cpu");
        assert_eq!(transcript.weights_file, "ggml-large-v3-turbo-q5_0.bin");
        assert_eq!(transcript.segments[0].text, "Bonjour");
    }
}

#[test]
#[ignore = "requires a locally built whisper-cli and real speech fixture"]
fn real_whisper_transcribes_wav() {
    let backend = std::env::var("SONAFOLIO_TEST_BACKEND").unwrap_or_else(|_| "cpu".into());
    let config = Configuration {
        executable: std::env::var_os("SONAFOLIO_TEST_WHISPER").unwrap().into(),
        model: std::env::var_os("SONAFOLIO_TEST_MODEL").unwrap().into(),
        language: Some("fr".into()),
        prompt: None,
        runtime: Runtime::WhisperCpp {
            cpu_only: backend == "cpu",
        },
        fallbacks: Vec::new(),
        timeout: Duration::from_secs(60),
    };
    let wav: PathBuf = std::env::var_os("SONAFOLIO_TEST_WAV").unwrap().into();
    let transcript = transcribe(&config, &wav).unwrap();
    let reader = hound::WavReader::open(&wav).unwrap();
    let duration = u64::from(reader.duration()) * 1000 / u64::from(reader.spec().sample_rate);
    assert!(
        transcript
            .segments
            .iter()
            .all(|segment| segment.end_ms <= duration)
    );
    assert_eq!(transcript.backend, backend);
    assert!(!transcript.segments.is_empty());
    assert!(
        transcript
            .segments
            .iter()
            .any(|segment| !segment.text.trim().is_empty())
    );
    assert!(
        transcript
            .segments
            .iter()
            .all(|segment| segment.end_ms >= segment.start_ms)
    );
    let streamed =
        transcribe_wav_bytes_with_cancel(&config, fs::read(&wav).unwrap(), &AtomicBool::new(false))
            .unwrap();
    assert_eq!(streamed.backend, backend);
    assert_eq!(streamed.language, transcript.language);
    assert_eq!(streamed.segments.len(), transcript.segments.len());
    for (stream, file) in streamed.segments.iter().zip(&transcript.segments) {
        assert_eq!(stream.text, file.text);
        assert_eq!(
            (stream.start_ms, stream.end_ms),
            (file.start_ms, file.end_ms)
        );
    }
}

#[test]
#[cfg(all(windows, target_arch = "x86_64"))]
#[ignore = "requires the verified Windows CPU and CUDA ZIPs and a speech fixture"]
fn pinned_windows_packages_supply_usable_speech_engines() {
    use sonafolio_speech::managed_runtime::{Compute, available, install, installed_executable};
    use std::sync::atomic::{AtomicBool, AtomicU64};

    let variable = |key| PathBuf::from(std::env::var_os(key).expect(key));
    let wav = variable("SONAFOLIO_TEST_WAV");
    let model = variable("SONAFOLIO_TEST_MODEL");
    let root = tempfile::tempdir().unwrap();
    let mut cpu = None;
    for (compute, key) in [
        (Compute::Cpu, "SONAFOLIO_TEST_CPU_RUNTIME_ZIP"),
        (Compute::Cuda, "SONAFOLIO_TEST_CUDA_RUNTIME_ZIP"),
    ] {
        let asset = available()
            .iter()
            .find(|asset| asset.backend == compute)
            .unwrap();
        let path = install(
            root.path(),
            asset,
            Some(&variable(key)),
            &AtomicBool::new(false),
            &AtomicU64::new(0),
        )
        .unwrap();
        assert_eq!(
            installed_executable(root.path(), asset).as_ref(),
            Some(&path)
        );
        let config = Configuration {
            executable: path.clone(),
            model: model.clone(),
            language: Some("fr".into()),
            prompt: None,
            runtime: Runtime::WhisperCpp {
                cpu_only: compute == Compute::Cpu,
            },
            fallbacks: cpu
                .clone()
                .into_iter()
                .map(|executable| sonafolio_speech::RuntimeFallback {
                    executable,
                    cpu_only: true,
                })
                .collect(),
            timeout: Duration::from_secs(60),
        };
        let transcript = transcribe(&config, &wav).unwrap();
        assert!(!transcript.segments.is_empty());
        assert!(if compute == Compute::Cpu {
            transcript.backend == "cpu"
        } else {
            matches!(transcript.backend.as_str(), "cpu" | "cuda")
        });
        eprintln!(
            "Managed {} engine transcribed with {}",
            compute.as_str(),
            transcript.backend
        );
        if compute == Compute::Cpu {
            cpu = Some(path);
        }
    }
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[ignore = "requires an Apple Silicon Mac with a local MLX Whisper environment and weights"]
fn real_mlx_transcribes_wav() {
    let config = Configuration {
        executable: std::env::var_os("SONAFOLIO_TEST_MLX_PYTHON")
            .unwrap()
            .into(),
        model: std::env::var_os("SONAFOLIO_TEST_MLX_MODEL").unwrap().into(),
        language: Some("fr".into()),
        prompt: None,
        runtime: Runtime::MlxWhisper,
        fallbacks: Vec::new(),
        timeout: Duration::from_secs(90),
    };
    let wav: PathBuf = std::env::var_os("SONAFOLIO_TEST_WAV").unwrap().into();
    let streamed =
        transcribe_wav_bytes_with_cancel(&config, fs::read(&wav).unwrap(), &AtomicBool::new(false));
    for transcript in [transcribe(&config, &wav), streamed] {
        let transcript = transcript.unwrap();
        assert_eq!(transcript.backend, "mlx");
        assert!(
            transcript
                .segments
                .iter()
                .any(|segment| !segment.text.trim().is_empty())
        );
    }
}
