use super::*;
use managed_runtime::fastflowlm::{
    TranscriptOptions, request, request_multipart, reserve_loopback_port,
};
#[cfg(windows)]
use std::os::windows::process::CommandExt;

struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Deserialize)]
struct Reply {
    language: Option<String>,
    segments: Vec<ServerSegment>,
}

#[derive(Deserialize)]
struct ServerSegment {
    text: String,
    start: f64,
    end: f64,
}

fn segments(reply: Vec<ServerSegment>, duration: Option<u64>) -> io::Result<Vec<Segment>> {
    let mut segments = Vec::new();
    for item in reply {
        if !item.start.is_finite()
            || !item.end.is_finite()
            || item.start < 0.0
            || item.end < item.start
        {
            return Err(io::Error::other(
                "Whisper server returned invalid timestamps.",
            ));
        }
        let start_ms = (item.start * 1000.0).round() as u64;
        let end_ms = (item.end * 1000.0).round() as u64;
        if duration.is_some_and(|end| start_ms >= end) {
            continue;
        }
        segments.push(Segment {
            text: item.text,
            start_ms,
            end_ms: duration.map_or(end_ms, |end| end_ms.min(end)),
        });
    }
    Ok(segments)
}

pub(super) fn transcribe(
    config: &Configuration,
    input: Input<'_>,
    cancelled: &AtomicBool,
    started: Instant,
    calibration: Option<&mut calibration::Probe>,
    control: &DecodeControl<'_>,
) -> io::Result<Transcript> {
    let executable = config.executable.canonicalize()?;
    let model_path = config.model.canonicalize()?;
    let tmp = tempfile::tempdir()?;
    let diagnostics = tmp.path().join("device.log");
    let public = tmp.path().join("public");
    fs::create_dir(&public)?;
    let port = reserve_loopback_port()?;
    let route = format!(
        "/{}",
        tmp.path().file_name().unwrap_or_default().to_string_lossy()
    );
    let deadline = started + config.timeout;
    let cpu_only = matches!(config.runtime, Runtime::WhisperCpp { cpu_only: true });
    let folder = executable.parent().unwrap_or_else(|| Path::new("."));
    let target_backend =
        if folder.join("ggml-hip.dll").is_file() || folder.join("libggml-hip.so").is_file() {
            "rocm"
        } else if folder.join("libggml-cuda.so").is_file() {
            "cuda"
        } else {
            "vulkan"
        };
    let mut command = Command::new(&executable);
    command.current_dir(folder);
    command
        .arg("-m")
        .arg(model_path)
        .args(["--host", "127.0.0.1", "--port", &port.to_string()])
        .args(["--request-path", &route, "--no-language-probabilities"])
        .arg("--public")
        .arg(public)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(File::create_new(&diagnostics)?));
    control.configure_whisper(&mut command, config, cancelled);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    if cpu_only {
        command
            .args(["--no-gpu", "--threads"])
            .arg(whisper_cpu_threads().to_string());
    }
    let mut process = ChildGuard(command.spawn()?);
    let pid = process.0.id();
    let health = format!("{route}/health");
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "transcription cancelled",
            ));
        }
        if Instant::now() >= deadline {
            return Err(timeout(&config.runtime));
        }
        if let Some(status) = process.0.try_wait()? {
            return Err(io::Error::other(format!(
                "Whisper server exited during startup ({status})."
            )));
        }
        let probe_deadline = deadline.min(Instant::now() + Duration::from_secs(2));
        match request(port, pid, "GET", &health, None, cancelled, probe_deadline) {
            Ok((200, _)) => break,
            Ok((503, _)) => (),
            Ok((status, _)) => {
                return Err(io::Error::other(format!(
                    "Whisper health check returned HTTP {status}."
                )));
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut
                ) => {}
            Err(error) => return Err(error),
        }
        thread::sleep(Duration::from_millis(50));
    }
    let mut log_bytes = Vec::new();
    File::open(diagnostics)?
        .take(64 * 1024)
        .read_to_end(&mut log_bytes)?;
    let log = String::from_utf8_lossy(&log_bytes);
    let backend = observed_backend(&config.runtime, &log);
    if !cpu_only && backend != target_backend {
        return Err(io::Error::other(format!(
            "Whisper server did not activate a {target_backend} device."
        )));
    }
    if let Some(probe) = calibration {
        probe.usage.sample(&process.0);
        probe.load_seconds = calibration::reported_load_seconds(&log);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(timeout(&config.runtime));
    }
    let duration = input.wav_duration_ms();
    let (path, bytes) = match input {
        Input::File(path) => (path, None),
        Input::Pipe(bytes) => (Path::new("audio.wav"), Some(bytes.as_ref())),
    };
    let prompt = config
        .prompt
        .as_deref()
        .map(|text| text.replace(['\r', '\n', '\0'], " "));
    let (status, body) = request_multipart(
        port,
        pid,
        path,
        bytes,
        &format!("{route}/inference"),
        TranscriptOptions {
            duration_ms: duration,
            language: config.language.as_deref().or(Some("auto")),
            prompt: prompt.as_deref(),
            timeout: remaining,
        },
        cancelled,
    )?;
    if status != 200 {
        return Err(io::Error::other(format!(
            "Whisper inference returned HTTP {status}."
        )));
    }
    let reply: Reply = serde_json::from_slice(&body).map_err(io::Error::other)?;
    let (weights_file, model) = whisper_model_identity(&config.model);
    Ok(Transcript {
        segments: segments(reply.segments, duration)?,
        language: reply.language.map(|language| {
            sonafolio_languages::Language::from_code_or_name(&language)
                .map_or(language, |known| known.code.to_owned())
        }),
        backend: backend.into(),
        initialized_ggml_backend: (backend != "unknown").then_some(backend),
        weights_file,
        model,
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a publisher Whisper server and an installed Whisper model"]
    fn linux_whisper_server_transcribes_through_verified_loopback() {
        let config = Configuration {
            executable: std::env::var_os("SONAFOLIO_TEST_WHISPER_SERVER")
                .expect("set SONAFOLIO_TEST_WHISPER_SERVER")
                .into(),
            model: std::env::var_os("SONAFOLIO_TEST_WHISPER_MODEL")
                .expect("set SONAFOLIO_TEST_WHISPER_MODEL")
                .into(),
            language: Some("fr".into()),
            prompt: None,
            runtime: Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(90),
        };
        let wav = fs::read(
            std::env::var_os("SONAFOLIO_TEST_WHISPER_WAV").expect("set SONAFOLIO_TEST_WHISPER_WAV"),
        )
        .unwrap();
        let transcript = crate::Transcriber::new(&config)
            .transcribe_wav_bytes(wav, &AtomicBool::new(false))
            .unwrap();
        assert_eq!(transcript.backend, "cpu");
        assert_eq!(transcript.language.as_deref(), Some("fr"));
        assert!(
            transcript
                .segments
                .iter()
                .any(|segment| segment.text.chars().any(char::is_alphanumeric))
        );
    }
}
