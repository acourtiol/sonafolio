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
    mut calibration: Option<&mut calibration::Probe>,
    control: &mut DecodeControl<'_>,
) -> io::Result<Transcript> {
    // A windowed pass keeps the successful route. On failure, dropping the
    // session before the normal retry loop prevents reuse on another device.
    loop {
        let reused = control.server.is_some();
        let mut session = match control.server.take() {
            Some(session) => session,
            None => Session::start(
                config,
                cancelled,
                started,
                calibration.as_deref_mut(),
                control,
            )?,
        };
        match session.transcribe(
            config,
            input,
            cancelled,
            started,
            calibration.as_deref_mut(),
            control,
        ) {
            Ok(transcript) => {
                if control.windowed {
                    control.server = Some(session);
                }
                return Ok(transcript);
            }
            Err(error) if is_transport_failure(&error) => {
                if !reused {
                    return Err(io::Error::other(format!(
                        "Whisper server transport failed: {error}"
                    )));
                }
                // Retry a lost connection once. The empty slot forces a new
                // child on the next iteration, with the original deadline.
            }
            Err(error) => return Err(error),
        }
    }
}

fn is_transport_failure(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionRefused
    ) || (error.kind() == io::ErrorKind::InvalidData
        && error.to_string() == "Local speech engine returned an invalid HTTP response.")
}

/// A server process scoped to one offline transcription. Dropping the session
/// reaps the helper even when a window fails or the caller is cancelled.
pub(super) struct Session {
    process: ChildGuard,
    _tmp: tempfile::TempDir,
    port: u16,
    pid: u32,
    route: String,
    backend: &'static str,
}

impl Session {
    pub(super) fn start(
        config: &Configuration,
        cancelled: &AtomicBool,
        started: Instant,
        calibration: Option<&mut calibration::Probe>,
        control: &DecodeControl<'_>,
    ) -> io::Result<Self> {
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
        let target_backend = (!cpu_only).then(|| whisper_backend(folder));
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
        File::open(&diagnostics)?
            .take(64 * 1024)
            .read_to_end(&mut log_bytes)?;
        let log = String::from_utf8_lossy(&log_bytes);
        let backend = observed_backend(&config.runtime, &log);
        if let Some(target_backend) = target_backend {
            if backend != target_backend {
                return Err(io::Error::other(format!(
                    "Whisper server did not activate a {target_backend} device."
                )));
            }
        }
        if let Some(probe) = calibration {
            probe.usage.sample(&process.0);
            probe.load_seconds = calibration::reported_load_seconds(&log);
        }
        Ok(Self {
            _tmp: tmp,
            process,
            port,
            pid,
            route,
            backend,
        })
    }

    pub(super) fn transcribe(
        &mut self,
        config: &Configuration,
        input: Input<'_>,
        cancelled: &AtomicBool,
        started: Instant,
        calibration: Option<&mut calibration::Probe>,
        _control: &DecodeControl<'_>,
    ) -> io::Result<Transcript> {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "transcription cancelled",
            ));
        }
        if let Some(status) = self.process.0.try_wait()? {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                format!("Whisper server exited ({status})."),
            ));
        }
        if let Some(probe) = calibration {
            probe.usage.sample(&self.process.0);
        }
        let remaining = (started + config.timeout).saturating_duration_since(Instant::now());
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
            self.port,
            self.pid,
            path,
            bytes,
            &format!("{}/inference", self.route),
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
            backend: self.backend.into(),
            initialized_ggml_backend: (self.backend != "unknown").then_some(self.backend),
            weights_file,
            model,
        })
    }
}

fn whisper_backend(folder: &Path) -> &'static str {
    if folder.join("libggml-cuda.so").is_file() {
        "cuda"
    } else {
        "vulkan"
    }
}

#[cfg(test)]
mod backend_tests {
    use super::*;

    #[test]
    fn keeps_vulkan_as_the_default_non_cpu_whisper_backend() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(whisper_backend(directory.path()), "vulkan");
    }
}

#[cfg(all(test, any(windows, target_os = "linux"), target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a publisher Whisper server and an installed Whisper model"]
    fn whisper_server_session_reuses_verified_loopback_process() {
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
        let wav: Arc<[u8]> = Arc::from(wav);
        let cancelled = AtomicBool::new(false);
        let mut control = DecodeControl {
            offline: true,
            windowed: true,
            ..Default::default()
        };
        let decode = |control: &mut DecodeControl<'_>, cancelled: &AtomicBool| {
            transcribe(
                &config,
                Input::Pipe(&wav),
                cancelled,
                Instant::now(),
                None,
                control,
            )
        };
        let assert_transcript = |transcript: Transcript| {
            assert_eq!(transcript.backend, "cpu");
            assert_eq!(transcript.language.as_deref(), Some("fr"));
            assert!(
                transcript
                    .segments
                    .iter()
                    .any(|segment| segment.text.chars().any(char::is_alphanumeric))
            );
        };
        let first = decode(&mut control, &cancelled).unwrap();
        assert_transcript(first);
        let original_pid = control.server.as_ref().unwrap().process.0.id();
        assert_transcript(decode(&mut control, &cancelled).unwrap());
        assert_eq!(
            control.server.as_ref().unwrap().process.0.id(),
            original_pid
        );
        {
            let child = &mut control.server.as_mut().unwrap().process.0;
            child.kill().unwrap();
            child.wait().unwrap();
        }
        let second = decode(&mut control, &cancelled).unwrap();
        assert_transcript(second);
        let recovered_pid = control.server.as_ref().unwrap().process.0.id();
        assert_ne!(recovered_pid, original_pid);

        cancelled.store(true, Ordering::Release);
        let error = decode(&mut control, &cancelled).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(control.server.is_none());
    }
}
