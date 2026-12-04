#![cfg(all(windows, target_arch = "x86_64"))]

use sonafolio_speech::{Configuration, Runtime, Transcriber};
use std::{path::PathBuf, sync::atomic::AtomicBool, time::Duration};

#[test]
#[ignore = "requires installed publisher engines, a verified Whisper model and a Vulkan GPU"]
fn publisher_whisper_transcribes_file_and_stream() {
    fn path(name: &str) -> PathBuf {
        std::env::var_os(name)
            .unwrap_or_else(|| panic!("Set {name}"))
            .into()
    }
    let audio = path("SONAFOLIO_TEST_WHISPER_AUDIO");
    let model = path("SONAFOLIO_TEST_WHISPER_MODEL");
    let wav = std::fs::read(&audio).unwrap();
    let cancel = AtomicBool::new(false);
    for (variable, cpu_only, backend) in [
        ("SONAFOLIO_TEST_WHISPER_CPU", true, "cpu"),
        ("SONAFOLIO_TEST_WHISPER_VULKAN", false, "vulkan"),
        ("SONAFOLIO_TEST_WHISPER_ROCM", false, "rocm"),
    ] {
        if backend == "rocm" && std::env::var_os(variable).is_none() {
            continue;
        }
        let config = Configuration {
            executable: path(variable),
            model: model.clone(),
            language: Some("en".into()),
            prompt: Some("President Kennedy".into()),
            runtime: Runtime::WhisperCpp { cpu_only },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(60),
        };
        let mut engine = Transcriber::new(&config);
        for result in [
            engine.transcribe_file(&audio, &cancel),
            engine.transcribe_wav_bytes(wav.clone(), &cancel),
        ] {
            let transcript = result.unwrap_or_else(|error| panic!("{backend}: {error}"));
            assert_eq!(transcript.backend, backend);
            assert!(
                transcript.segments.iter().any(|segment| {
                    segment.end_ms > segment.start_ms
                        && segment.text.to_lowercase().contains("country")
                }),
                "{backend}: {transcript:?}"
            );
        }
    }
}
