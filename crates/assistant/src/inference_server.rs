use super::{
    InferenceOutput, MAX_TRANSCRIPT_OUTPUT, observed_backend, prepare_command, preview_text,
    read_tail, startup_error, stop,
};
use crate::{SummaryError, SummaryRuntime, calibration::Observation};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    net::TcpListener,
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const MAX_SSE_BYTES: u64 = 8 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(100);

pub(super) fn run(
    runtime: &SummaryRuntime,
    prompt: super::Prompt<'_>,
    cancelled: &AtomicBool,
    started: Instant,
    mut on_preview: impl FnMut(&str),
    mut observation: Option<&mut Observation>,
) -> Result<InferenceOutput, SummaryError> {
    crate::check(cancelled, started, runtime.job_timeout)?;
    let attempt_started = Instant::now();
    let dir = tempfile::tempdir()?;
    let key = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let key_path = dir.path().join("api-key.txt");
    let headers_path = dir.path().join("headers.txt");
    let request_path = dir.path().join("request.json");
    let stream_path = dir.path().join("stream.sse");
    let status_path = dir.path().join("http-status.txt");
    let stderr_path = dir.path().join("server-stderr.txt");
    write_private(&key_path, key.as_bytes())?;
    write_private(
        &headers_path,
        format!("Content-Type: application/json\nAuthorization: Bearer {key}\n").as_bytes(),
    )?;
    let port = reserve_loopback_port()?;
    let origin = format!("http://127.0.0.1:{port}");
    let request = chat_request(&prompt);
    write_private(
        &request_path,
        &serde_json::to_vec(&request).map_err(|e| {
            SummaryError::Generation(format!("Could not prepare the local model request: {e}"))
        })?,
    )?;

    let mut server_command = Command::new(&runtime.executable);
    server_command
        .arg("-m")
        .arg(prompt.model)
        .arg("-c")
        .arg(prompt.context.to_string())
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .arg("--api-key-file")
        .arg(&key_path)
        .args([
            "--offline",
            "--no-ui",
            "-lv",
            "4",
            "--parallel",
            "1",
            "--reasoning",
            "off",
            "--cors-origins",
        ])
        .arg(&origin)
        .args([
            "--cors-methods",
            "POST",
            "--cors-headers",
            "Authorization,Content-Type",
            "--no-cors-credentials",
        ])
        .env_remove("LLAMA_ARG_SERVER_BASE")
        .env_remove("LLAMA_API_KEY")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("all_proxy")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(File::create(&stderr_path)?));
    if runtime.expected_backend == Some("hexagon") {
        server_command.args(["--device", "HTP0"]);
    }
    if let Some(layers) = runtime.gpu_layers {
        server_command.arg("-ngl").arg(layers.to_string());
    }
    prepare_command(&mut server_command);
    let mut server = ChildGuard::spawn(server_command).map_err(startup_error)?;
    #[cfg(windows)]
    let _server_job = attach_job(&server.child);

    loop {
        check_limits(cancelled, started, attempt_started, runtime)?;
        if let Some(observation) = observation.as_deref_mut() {
            observation.memory(&server.child);
        }
        if server.ready_or_exited(port, &stderr_path)? {
            if let Some(observation) = observation.as_deref_mut() {
                observation.loaded(attempt_started);
            }
            break;
        }
        std::thread::sleep(POLL);
    }

    if let Some(expected) = runtime.expected_backend {
        let diagnostic = read_tail(&stderr_path, 64 * 1024).unwrap_or_default();
        let observed = observed_backend(runtime, &diagnostic);
        if observed != expected {
            return Err(SummaryError::Startup(format!(
                "The local model server reported {observed} instead of the selected {expected} backend."
            )));
        }
    }

    let mut curl_command = Command::new(curl_path()?);
    curl_command
        .args([
            "--disable",
            "--silent",
            "--show-error",
            "--no-buffer",
            "--fail-with-body",
            "--noproxy",
            "*",
            "--proto",
            "=http",
            "--connect-timeout",
            "3",
            "--max-time",
            &remaining_attempt(attempt_started, runtime)?
                .as_secs()
                .max(1)
                .to_string(),
            "--request",
            "POST",
        ])
        .arg("--header")
        .arg(format!("@{}", headers_path.display()))
        .arg("--data-binary")
        .arg(format!("@{}", request_path.display()))
        .arg("--output")
        .arg(&stream_path)
        .arg("--write-out")
        .arg("%{http_code}")
        .arg(format!("{origin}/v1/chat/completions"))
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("all_proxy")
        .stdin(Stdio::null())
        .stdout(Stdio::from(File::create(&status_path)?))
        .stderr(Stdio::null());
    prepare_command(&mut curl_command);
    let mut curl = ChildGuard::spawn(curl_command)?;
    #[cfg(windows)]
    let _curl_job = attach_job(&curl.child);

    let mut sse = SseAccumulator::default();
    let mut offset = 0;
    let mut previous_preview = String::new();
    let status = loop {
        check_limits(cancelled, started, attempt_started, runtime)?;
        if let Some(observation) = observation.as_deref_mut() {
            observation.memory(&server.child);
        }
        if let Some(status) = curl.child.try_wait()? {
            break status;
        }
        consume_stream(&stream_path, &mut offset, &mut sse)?;
        if let Some(markers) = &prompt.preview
            && let Some(text) = preview_text(&sse.answer, markers)
            && text != previous_preview
        {
            on_preview(text);
            previous_preview = text.to_owned();
        }
        std::thread::sleep(POLL);
    };
    // Include bytes written immediately before curl exited.
    consume_stream(&stream_path, &mut offset, &mut sse)?;
    // curl exit 7 means the loopback connection could not be established.
    // Once a request could have reached the server, only that attempt owns it.
    if status.code() == Some(7) && offset == 0 {
        return Err(SummaryError::Startup(
            "The local model server could not accept a connection.".into(),
        ));
    }
    if !status.success() {
        return Err(SummaryError::Generation(if status.code() == Some(22) {
            "The local model server rejected the request.".into()
        } else {
            format!("The local model connection ended with {status}.")
        }));
    }
    let http_status = fs::read_to_string(&status_path).unwrap_or_default();
    if http_status.trim() != "200" {
        return Err(SummaryError::Generation(format!(
            "The local model server returned HTTP {}.",
            http_status.trim().chars().take(3).collect::<String>()
        )));
    }
    if !sse.done {
        return Err(SummaryError::Generation(
            "The local model stream ended before generation completed.".into(),
        ));
    }
    if sse.answer.len() as u64 > MAX_TRANSCRIPT_OUTPUT {
        return Err(SummaryError::Generation(
            "The local model returned too much output.".into(),
        ));
    }

    // Stop the server before reading its diagnostic tail; it is scoped to this request only.
    server.stop();
    let diagnostic = read_tail(&stderr_path, 64 * 1024).unwrap_or_default();
    if let Some(observation) = observation {
        observation.finish(attempt_started, &diagnostic);
    }
    Ok(InferenceOutput {
        transcript: sse.answer.trim().to_owned(),
        backend: observed_backend(runtime, &diagnostic),
        local_natural_stop: sse.natural_stop,
    })
}

fn chat_request(prompt: &super::Prompt<'_>) -> Value {
    let mut request = json!({
        "model": "local",
        "messages": [
            {"role": "system", "content": crate::writing::SYSTEM},
            {"role": "user", "content": prompt.text}
        ],
        "max_tokens": prompt.output_tokens,
        "stream": true,
        "reasoning_effort": "none"
    });
    if let Some(temperature) = prompt.temperature {
        request["temperature"] = json!(temperature);
    }
    request
}

pub(crate) fn reserve_loopback_port() -> io::Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

pub(crate) fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::fs::OpenOptions;
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?
            .write_all(contents)
    }
    #[cfg(windows)]
    {
        use std::fs::OpenOptions;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?
            .write_all(contents)
    }
}

pub(crate) fn curl_path() -> Result<std::path::PathBuf, SummaryError> {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").ok_or_else(|| {
            SummaryError::Generation("Windows system curl is unavailable.".into())
        })?;
        Ok(std::path::PathBuf::from(root).join("System32/curl.exe"))
    }
    #[cfg(unix)]
    {
        let path = Path::new("/usr/bin/curl");
        if path.is_file() {
            Ok(path.to_owned())
        } else {
            Err(SummaryError::Generation(
                "The system curl utility is unavailable.".into(),
            ))
        }
    }
}

fn check_limits(
    cancelled: &AtomicBool,
    started: Instant,
    attempt_started: Instant,
    runtime: &SummaryRuntime,
) -> Result<(), SummaryError> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(SummaryError::Cancelled);
    }
    if started.elapsed() > runtime.job_timeout {
        return Err(SummaryError::Deadline);
    }
    if attempt_started.elapsed() > runtime.attempt_timeout {
        return Err(SummaryError::Generation(
            "The local model took too long to respond.".into(),
        ));
    }
    Ok(())
}

fn remaining_attempt(
    attempt_started: Instant,
    runtime: &SummaryRuntime,
) -> Result<Duration, SummaryError> {
    runtime
        .attempt_timeout
        .checked_sub(attempt_started.elapsed())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| SummaryError::Generation("The local model took too long to respond.".into()))
}

fn consume_stream(
    path: &Path,
    offset: &mut u64,
    stream: &mut SseAccumulator,
) -> Result<(), SummaryError> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let size = file.metadata()?.len();
    if size > MAX_SSE_BYTES {
        return Err(SummaryError::Generation(
            "The local model stream exceeded its size limit.".into(),
        ));
    }
    if size < *offset {
        return Err(SummaryError::Generation(
            "The local model stream changed unexpectedly.".into(),
        ));
    }
    file.seek(SeekFrom::Start(*offset))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    *offset += bytes.len() as u64;
    stream.feed(&bytes)
}

#[derive(Default)]
struct SseAccumulator {
    pending: Vec<u8>,
    answer: String,
    done: bool,
    natural_stop: bool,
}

impl SseAccumulator {
    fn feed(&mut self, bytes: &[u8]) -> Result<(), SummaryError> {
        self.pending.extend_from_slice(bytes);
        if self.pending.len() > 1024 * 1024 {
            return Err(SummaryError::Generation(
                "The local model sent an oversized stream event.".into(),
            ));
        }
        while let Some(newline) = self.pending.iter().position(|byte| *byte == b'\n') {
            let line = self.pending.drain(..=newline).collect::<Vec<_>>();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(data) = line.strip_prefix("data:") {
                self.event(data.trim_start())?;
            }
        }
        Ok(())
    }

    fn event(&mut self, data: &str) -> Result<(), SummaryError> {
        if data == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let value: Value = serde_json::from_str(data).map_err(|_| {
            SummaryError::Generation("The local model sent an invalid stream event.".into())
        })?;
        if let Some(error) = value.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("The local model could not generate a response.");
            return Err(SummaryError::Generation(
                message.chars().take(300).collect(),
            ));
        }
        let Some(choices) = value.get("choices").and_then(Value::as_array) else {
            return Ok(());
        };
        let Some(choice) = choices.first() else {
            return Ok(());
        };
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.natural_stop = reason == "stop";
        }
        if let Some(content) = choice.pointer("/delta/content").and_then(Value::as_str) {
            if self.answer.len().saturating_add(content.len()) as u64 > MAX_TRANSCRIPT_OUTPUT {
                return Err(SummaryError::Generation(
                    "The local model returned too much output.".into(),
                ));
            }
            self.answer.push_str(content);
        }
        Ok(())
    }
}

// Recent llama.cpp releases print localhost even for an explicit IPv4 bind.
// The client still connects only to the 127.0.0.1 endpoint it selected.
pub(crate) fn ready_line(line: &str, port: u16) -> bool {
    let Some((_, address)) = line.split_once("listening on http://") else {
        return false;
    };
    let Some((host, reported_port)) = address.trim_end().trim_end_matches('/').split_once(':')
    else {
        return false;
    };
    matches!(host, "localhost" | "127.0.0.1") && reported_port.parse::<u16>() == Ok(port)
}

pub(crate) struct ChildGuard {
    pub(crate) child: Child,
}

impl ChildGuard {
    pub(crate) fn spawn(mut command: Command) -> io::Result<Self> {
        Ok(Self {
            child: command.spawn()?,
        })
    }

    pub(crate) fn ready_or_exited(
        &mut self,
        port: u16,
        stderr: &Path,
    ) -> Result<bool, SummaryError> {
        if let Some(status) = self.child.try_wait()? {
            let detail = read_tail(stderr, 2000).unwrap_or_default();
            return Err(SummaryError::Startup(if detail.trim().is_empty() {
                format!("The local model server exited with {status}.")
            } else {
                format!(
                    "The local model server exited with {status}. {}",
                    detail.trim()
                )
            }));
        }
        let diagnostic = read_tail(stderr, 64 * 1024).unwrap_or_default();
        Ok(diagnostic.lines().any(|line| ready_line(line, port)))
    }

    pub(crate) fn stop(&mut self) {
        stop(&mut self.child);
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            self.stop();
        }
    }
}

#[cfg(windows)]
pub(crate) fn attach_job(child: &Child) -> Option<std::os::windows::io::OwnedHandle> {
    super::attach_job(child)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_requires_the_selected_loopback_port() {
        for host in ["localhost", "127.0.0.1"] {
            let line = format!("I srv  server_on_li: listening on http://{host}:56409");
            assert!(ready_line(&line, 56409));
            assert!(!ready_line(&line, 5640));
        }
        assert!(!ready_line(
            "listening on http://localhost.example:56409",
            56409
        ));
        assert!(!ready_line("listening on http://0.0.0.0:56409", 56409));
    }

    #[test]
    fn streams_only_content_and_requires_the_done_sentinel() {
        let mut stream = SseAccumulator::default();
        stream
            .feed(b"data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hidden\",\"content\":\"hello\"}}]}\n")
            .unwrap();
        assert_eq!(stream.answer, "hello");
        assert!(!stream.done);
        assert!(!stream.natural_stop);
        stream
            .event(r#"{"choices":[{"finish_reason":"stop"}]}"#)
            .unwrap();
        assert!(stream.natural_stop);
        stream.feed(b"data: [DONE]\n").unwrap();
        assert!(stream.done);
        let mut capped = SseAccumulator::default();
        capped
            .feed(b"data: {\"choices\":[{\"finish_reason\":\"length\"}]}\ndata: [DONE]\n")
            .unwrap();
        assert!(capped.done && !capped.natural_stop);
    }

    #[test]
    fn rejects_invalid_and_oversized_stream_events() {
        let mut stream = SseAccumulator::default();
        assert!(stream.feed(b"data: not-json\n").is_err());
        assert!(stream.feed(&vec![b'x'; 1024 * 1024 + 1]).is_err());
    }

    #[test]
    fn cancellation_interrupts_the_server_attempt() {
        let cancelled = AtomicBool::new(true);
        let runtime = SummaryRuntime::new("llama-server");
        assert!(matches!(
            check_limits(&cancelled, Instant::now(), Instant::now(), &runtime),
            Err(SummaryError::Cancelled)
        ));
    }

    #[test]
    fn request_preserves_bounds_and_optional_temperature() {
        let prompt = super::super::Prompt {
            model: Path::new("model.gguf"),
            text: "test prompt",
            context: 1234,
            output_tokens: 321,
            temperature: Some(0.25),
            preview: None,
        };
        let request = chat_request(&prompt);
        assert_eq!(request["max_tokens"], 321);
        assert_eq!(request["temperature"], 0.25);
        assert_eq!(
            request["messages"],
            json!([
                {"role": "system", "content": crate::writing::SYSTEM},
                {"role": "user", "content": "test prompt"}
            ])
        );
        assert_eq!(request["reasoning_effort"], "none");
        assert_eq!(request["stream"], true);
    }
}
