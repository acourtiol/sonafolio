//! Run Sonafolio's on-device transcription calibration without opening the desktop app.

use sonafolio_speech::{
    Configuration, OpenVinoDevice, Runtime, Transcriber,
    calibration::{self, Sample},
};
use std::{
    env, io,
    path::PathBuf,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    let [
        mode,
        engine,
        weights,
        audio,
        language,
        repeat,
        trailing @ ..,
    ] = args.as_slice()
    else {
        return Err(
            "Usage: benchmark_local MODE ENGINE MODEL WAV LANGUAGE REPEATS [SHERPA_ROOT] [--pilot-reference]".into(),
        );
    };
    let mode = mode.to_str().ok_or("MODE must be a backend name")?;
    let pilot_reference = trailing.iter().any(|arg| arg == "--pilot-reference");
    let runtime_args = trailing
        .iter()
        .filter(|arg| arg.as_os_str() != "--pilot-reference")
        .collect::<Vec<_>>();
    let runtime = match (mode, runtime_args.as_slice()) {
        ("cpu", []) => Runtime::WhisperCpp { cpu_only: true },
        ("vulkan" | "rocm" | "cuda" | "metal", []) => Runtime::WhisperCpp { cpu_only: false },
        ("coreml", []) => Runtime::WhisperCppCoreMl,
        ("mlx", []) => Runtime::MlxWhisper,
        ("openvino-npu", []) => Runtime::WhisperOpenVino {
            device: OpenVinoDevice::Npu,
        },
        ("openvino-gpu", []) => Runtime::WhisperOpenVino {
            device: OpenVinoDevice::Gpu,
        },
        ("fastflowlm-npu", []) => Runtime::FastFlowLmWhisper {
            fallback_model: None,
        },
        ("parakeet", [directory]) => Runtime::Parakeet {
            directory: PathBuf::from(directory).canonicalize()?,
        },
        _ => return Err("Unsupported mode or runtime path".into()),
    };
    let expected = match mode {
        "parakeet" => "cpu",
        "openvino-npu" | "fastflowlm-npu" => "npu",
        _ => mode,
    };
    let repeats = repeat
        .to_str()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=12).contains(value))
        .ok_or("REPEATS must be between 1 and 12")?;
    let language = language
        .to_str()
        .ok_or("LANGUAGE must be a language code or auto")?;
    let configuration = Configuration {
        executable: PathBuf::from(engine).canonicalize()?,
        model: PathBuf::from(weights).canonicalize()?,
        language: (language != "auto" && mode != "parakeet").then(|| language.to_owned()),
        prompt: None,
        runtime,
        fallbacks: Vec::new(),
        timeout: Duration::from_secs(120),
    };
    let cancelled = AtomicBool::new(false);
    let mut sample = Sample::from_wav(&PathBuf::from(audio), &cancelled)?;
    if pilot_reference {
        // Use only for the exact bundled bilingual pilot fixture. The app's
        // bounded recognizer checks known EN/FR cues, not arbitrary samples.
        sample = sample.with_pilot_reference();
    }
    let mut measurements = Vec::new();
    for _ in 0..repeats {
        let profile = calibration::measure(&configuration, &sample, mode.into(), &cancelled)?;
        validate_backend(expected, &profile.backend)?;
        measurements.push(profile);
    }
    // Reuse the production transcriber. Streaming helpers can retain their loaded model,
    // while one-shot helpers still pay startup and model loading on every request.
    let mut transcriber = Transcriber::new(&configuration);
    let mut persistent_seconds = Vec::new();
    let mut result = None;
    for _ in 0..repeats.max(2) {
        let started = Instant::now();
        let transcript =
            transcriber.transcribe_wav_bytes(sample.full_wav_bytes().to_vec(), &cancelled)?;
        validate_backend(expected, &transcript.backend)?;
        persistent_seconds.push(started.elapsed().as_secs_f64());
        result = Some(transcript);
    }
    let transcript = result.expect("the repeat count is at least two");
    let segments = transcript.segments.into_iter().map(|segment| {
        serde_json::json!({"start_ms": segment.start_ms, "end_ms": segment.end_ms, "text": segment.text})
    }).collect::<Vec<_>>();
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "requested": mode,
            "backend": transcript.backend,
            "initialized_ggml_backend": transcript.initialized_ggml_backend,
            "model": transcript.model,
            "weights": transcript.weights_file,
            "language": transcript.language,
            "pilot_reference_requested": pilot_reference,
            "measurements": measurements,
            "persistent_seconds": persistent_seconds,
            "reuses_loaded_helper": matches!(
                configuration.runtime,
                Runtime::Parakeet { .. } | Runtime::FastFlowLmWhisper { .. }
            ),
            "segments": segments,
        }))?
    );
    Ok(())
}

fn validate_backend(expected: &str, actual: &str) -> io::Result<()> {
    if actual == expected {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "Requested {expected}, reported {actual}"
    )))
}
