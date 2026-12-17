//! Local llama-server transport for semantic text embeddings.
//!
//! A session keeps one model server warm. Each bounded input batch is piped to curl so raw text
//! stays in memory and never appears in process arguments, files, or logs.

use crate::{SummaryError, inference::inference_server as server};
use serde_json::{Value, json};
use sonafolio_speech::{
    calibration::ProcessUsage, catalog::EmbeddingModel, managed_runtime::Compute,
};
use std::{
    collections::VecDeque,
    env,
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    marker::PhantomData,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tempfile::{NamedTempFile, TempDir};
use uuid::Uuid;

pub(crate) const CONTEXT_TOKENS: usize = 2048;
const MAX_BATCH: usize = 8;
const MAX_INPUT_BYTES: usize = 16 * 1024;
const MAX_BATCH_INPUT_BYTES: usize = 64 * 1024;
const MAX_REQUEST_BYTES: u64 = 512 * 1024;
const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_VECTOR_DIMENSIONS: usize = 4096;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(600);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
const POLL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Flavor {
    EmbeddingGemma,
    Qwen3,
    BgeM3,
}

impl From<EmbeddingModel> for Flavor {
    fn from(model: EmbeddingModel) -> Self {
        match model {
            EmbeddingModel::Gemma => Self::EmbeddingGemma,
            EmbeddingModel::Qwen3 => Self::Qwen3,
            EmbeddingModel::BgeM3 => Self::BgeM3,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputKind {
    Query,
    Passage,
}

/// One persistent local embedding model server.
///
/// This type is intentionally not `Send`; the desktop owns it on one background worker thread.
pub struct Session {
    server: server::ChildGuard,
    #[cfg(windows)]
    _server_job: Option<std::os::windows::io::OwnedHandle>,
    _directory: TempDir,
    curl_executable: PathBuf,
    origin: String,
    headers_path: PathBuf,
    stderr_reader: Option<thread::JoinHandle<()>>,
    flavor: Flavor,
    dimensions: usize,
    gpu_devices: Vec<String>,
    _thread_affine: PhantomData<Rc<()>>,
}

impl Session {
    pub(crate) fn sample_usage(&self, usage: &mut ProcessUsage) {
        usage.sample(&self.server.child);
    }

    pub fn start(
        executable: &Path,
        model: &Path,
        flavor: Flavor,
        dimensions: usize,
        cancelled: &AtomicBool,
    ) -> Result<Self, SummaryError> {
        Self::start_with_gpu_offload(
            executable,
            model,
            flavor,
            dimensions,
            Compute::Cpu,
            cancelled,
        )
    }

    /// Starts an embedding server that may use its GPU backend. Kept separate
    /// from `start` so existing callers retain their CPU-only behavior.
    pub fn start_with_gpu_offload(
        executable: &Path,
        model: &Path,
        flavor: Flavor,
        dimensions: usize,
        expected_backend: Compute,
        cancelled: &AtomicBool,
    ) -> Result<Self, SummaryError> {
        check_cancelled(cancelled)?;
        validate_configuration(executable, model, flavor, dimensions)?;

        let directory = tempfile::tempdir()?;
        let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let key_path = directory.path().join("embedding-api-key.txt");
        let headers_path = directory.path().join("embedding-headers.txt");
        server::write_private(&key_path, key.as_bytes())?;
        server::write_private(
            &headers_path,
            format!("Content-Type: application/json\nAuthorization: Bearer {key}\n").as_bytes(),
        )?;

        let port = server::reserve_loopback_port()?;
        let origin = format!("http://127.0.0.1:{port}");
        let mut command = Command::new(executable);
        command
            .arg("-m")
            .arg(model)
            .arg("--embedding")
            .arg("--pooling")
            .arg(pooling(flavor))
            .arg("-c")
            .arg(CONTEXT_TOKENS.to_string())
            .arg("-b")
            .arg(CONTEXT_TOKENS.to_string())
            .arg("-ub")
            .arg(CONTEXT_TOKENS.to_string())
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
                if expected_backend == Compute::Cpu {
                    "3"
                } else {
                    "4"
                },
                "--parallel",
                "1",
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
            .arg("-ngl")
            .arg(if expected_backend == Compute::Cpu {
                "0"
            } else {
                "99"
            })
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if expected_backend == Compute::Hexagon {
            command.args(["--device", "HTP0"]);
        }
        isolate_runtime_environment(&mut command);
        crate::inference::prepare_command(&mut command);
        let mut child = server::ChildGuard::spawn(command)?;
        #[cfg(windows)]
        let _server_job = server::attach_job(&child.child);
        let stderr = child.child.stderr.take().ok_or_else(|| {
            SummaryError::Generation("Could not monitor the local embedding server.".into())
        })?;
        let ready = Arc::new(AtomicBool::new(false));
        let gpu_layers = Arc::new(AtomicUsize::new(0));
        let gpu_devices = Arc::new(Mutex::new(Vec::new()));
        let stderr_reader = drain_server_stderr(
            stderr,
            format!("listening on {origin}"),
            ready.clone(),
            gpu_layers.clone(),
            gpu_devices.clone(),
        )?;
        let curl_executable = server::curl_path()?.to_owned();

        let started = Instant::now();
        loop {
            check_startup(cancelled, started)?;
            if let Some(status) = child.child.try_wait()? {
                return Err(SummaryError::Generation(format!(
                    "The local embedding server exited during startup ({status})."
                )));
            }
            if ready.load(Ordering::Acquire) {
                break;
            }
            thread::sleep(POLL);
        }
        if expected_backend != Compute::Cpu && gpu_layers.load(Ordering::Acquire) == 0 {
            child.stop();
            let _ = stderr_reader.join();
            return Err(SummaryError::Generation(format!(
                "The embedding runtime did not offload any layers to the selected {} backend.",
                expected_backend.as_str()
            )));
        }

        let gpu_devices = gpu_devices
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        Ok(Self {
            server: child,
            #[cfg(windows)]
            _server_job,
            _directory: directory,
            curl_executable,
            origin,
            headers_path,
            stderr_reader: Some(stderr_reader),
            flavor,
            dimensions,
            gpu_devices,
            _thread_affine: PhantomData,
        })
    }

    /// Ordered, startup-reported GPU devices, with changing free-memory figures removed.
    /// An empty list means the launcher version did not provide a usable identity.
    pub fn gpu_devices(&self) -> &[String] {
        &self.gpu_devices
    }

    /// Whether all startup-reported GPU devices identify the requested backend.
    pub fn reports_gpu_backend(&self, backend: Compute) -> bool {
        !self.gpu_devices.is_empty()
            && self
                .gpu_devices
                .iter()
                .all(|device| gpu_device_matches(device, backend))
    }

    /// Check that this server's query and passage vectors can share the CPU index.
    pub fn verify_gpu_parity(
        &mut self,
        executable: &Path,
        weights: &Path,
        cancelled: &AtomicBool,
    ) -> Result<(), SummaryError> {
        const QUERIES: [&str; 2] = [
            "When is the project delivery scheduled?",
            "Who owns the remaining test action?",
        ];
        const PASSAGES: [&str; 2] = [
            "The team plans to deliver the project on Friday.",
            "Morgan will complete the remaining tests by Wednesday.",
        ];
        let mut cpu = Self::start(executable, weights, self.flavor, self.dimensions, cancelled)?;
        for (kind, texts) in [
            (InputKind::Query, QUERIES.as_slice()),
            (InputKind::Passage, PASSAGES.as_slice()),
        ] {
            let expected = cpu.embed(kind, texts, cancelled)?;
            let actual = self.embed(kind, texts, cancelled)?;
            if expected.len() != texts.len()
                || actual.len() != expected.len()
                || expected
                    .iter()
                    .zip(&actual)
                    .any(|(left, right)| !embedding_vectors_match(left, right))
            {
                return Err(SummaryError::Generation(
                    "GPU embedding parity check failed for the selected model.".into(),
                ));
            }
        }
        Ok(())
    }

    /// Embeds up to eight query or passage strings in one HTTP batch.
    pub fn embed(
        &mut self,
        kind: InputKind,
        inputs: &[&str],
        cancelled: &AtomicBool,
    ) -> Result<Vec<Vec<f32>>, SummaryError> {
        check_cancelled(cancelled)?;
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        if inputs.len() > MAX_BATCH {
            return Err(invalid(
                "An embedding batch may contain at most eight inputs.",
            ));
        }

        let mut total_input_bytes = 0usize;
        let prompts = inputs
            .iter()
            .map(|text| {
                if text.len() > MAX_INPUT_BYTES {
                    return Err(invalid("An embedding input exceeded the local size limit."));
                }
                total_input_bytes = total_input_bytes.saturating_add(text.len());
                if total_input_bytes > MAX_BATCH_INPUT_BYTES {
                    return Err(invalid(
                        "The embedding batch exceeded the local size limit.",
                    ));
                }
                Ok(format_prompt(self.flavor, kind, text))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let request = json!({
            "model": "local",
            "input": prompts,
            "encoding_format": "float"
        });
        let request_bytes = serde_json::to_vec(&request).map_err(|error| {
            SummaryError::Generation(format!("Could not prepare local embedding input: {error}"))
        })?;
        if request_bytes.len() as u64 > MAX_REQUEST_BYTES {
            return Err(invalid(
                "The embedding request exceeded the local size limit.",
            ));
        }

        let response_temp = NamedTempFile::new_in(self._directory.path())?.into_temp_path();
        let response_path: &Path = response_temp.as_ref();
        let status_file = NamedTempFile::new_in(self._directory.path())?;
        let url = format!("{}/v1/embeddings", self.origin);
        let headers_arg = at_file(&self.headers_path);
        let remaining = REQUEST_TIMEOUT.as_secs().max(1).to_string();

        let mut command = Command::new(&self.curl_executable);
        command
            .args([
                "--disable",
                "--silent",
                "--show-error",
                "--noproxy",
                "*",
                "--proto",
                "=http",
                "--connect-timeout",
                "3",
                "--max-time",
                &remaining,
                "--request",
                "POST",
                "--header",
            ])
            .arg(headers_arg)
            .args(["--data-binary", "@-"])
            .arg("--output")
            .arg(response_path)
            .arg("--write-out")
            .arg("%{http_code}")
            .arg(&url)
            .stdout(Stdio::from(status_file.reopen()?))
            .stderr(Stdio::null())
            .stdin(Stdio::piped());
        isolate_runtime_environment(&mut command);
        crate::inference::prepare_command(&mut command);
        let mut curl = server::ChildGuard::spawn(command)?;
        #[cfg(windows)]
        let _curl_job = server::attach_job(&curl.child);
        let stdin = curl.child.stdin.take().ok_or_else(|| {
            SummaryError::Generation("Could not open the local embedding request pipe.".into())
        })?;
        let writer = thread::Builder::new()
            .name("sonafolio-embedding-request".into())
            .spawn(move || {
                let mut stdin = stdin;
                let result = stdin.write_all(&request_bytes);
                drop(stdin);
                result
            })?;
        let started = Instant::now();
        let status = loop {
            if let Err(error) = check_request(cancelled, started) {
                curl.stop();
                let _ = writer.join();
                self.server.stop();
                return Err(error);
            }
            if fs::metadata(response_path)?.len() > MAX_RESPONSE_BYTES {
                curl.stop();
                let _ = writer.join();
                self.server.stop();
                return Err(invalid(
                    "The local embedding server returned too much data.",
                ));
            }
            if let Some(status) = curl.child.try_wait()? {
                break status;
            }
            // Fail promptly if the persistent server crashed while the request was in flight.
            if let Err(error) = self.ensure_server_alive() {
                curl.stop();
                let _ = writer.join();
                return Err(error);
            }
            thread::sleep(POLL);
        };
        let write_result = writer.join().map_err(|_| {
            SummaryError::Generation(
                "The local embedding request pipe stopped unexpectedly.".into(),
            )
        })?;
        if !status.success() {
            return Err(SummaryError::Generation(
                "The local embedding request did not complete successfully.".into(),
            ));
        }
        write_result.map_err(|_| {
            SummaryError::Generation("Could not send the local embedding request.".into())
        })?;
        self.ensure_server_alive()?;
        let http_status = fs::read_to_string(status_file.path())?;
        if http_status.trim() != "200" {
            return Err(SummaryError::Generation(format!(
                "The local embedding server returned HTTP {}.",
                http_status.trim().chars().take(3).collect::<String>()
            )));
        }
        if fs::metadata(response_path)?.len() > MAX_RESPONSE_BYTES {
            return Err(invalid(
                "The local embedding server returned too much data.",
            ));
        }
        let bytes = fs::read(response_path)?;
        parse_response(&bytes, inputs.len(), self.dimensions)
    }

    fn ensure_server_alive(&mut self) -> Result<(), SummaryError> {
        if let Some(status) = self.server.child.try_wait()? {
            return Err(SummaryError::Generation(format!(
                "The local embedding server stopped unexpectedly ({status})."
            )));
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.server.stop();
        if let Some(reader) = self.stderr_reader.take() {
            let _ = reader.join();
        }
    }
}

fn drain_server_stderr(
    mut stderr: std::process::ChildStderr,
    marker: String,
    ready: Arc<AtomicBool>,
    gpu_layers: Arc<AtomicUsize>,
    gpu_devices: Arc<Mutex<Vec<String>>>,
) -> io::Result<thread::JoinHandle<()>> {
    let marker = marker.into_bytes();
    thread::Builder::new()
        .name("sonafolio-embedding-server-log-drain".into())
        .spawn(move || {
            let mut matcher = StreamMarker::new(marker);
            let mut line = Vec::with_capacity(256);
            let mut buffer = [0u8; 1024];
            loop {
                match stderr.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        for byte in &buffer[..count] {
                            if *byte == b'\n' {
                                if let Some(layers) = parse_gpu_layers(&line) {
                                    gpu_layers.fetch_max(layers, Ordering::Release);
                                }
                                if !ready.load(Ordering::Relaxed)
                                    && let Some(device) = parse_gpu_device(&line)
                                {
                                    let mut devices = gpu_devices
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner());
                                    if devices.len() < 32 && !devices.iter().any(|id| id == device)
                                    {
                                        devices.push(device.to_owned());
                                    }
                                }
                                line.clear();
                            } else if line.len() < 8192 {
                                line.push(*byte);
                            }
                        }
                        if !ready.load(Ordering::Relaxed) && matcher.feed(&buffer[..count]) {
                            ready.store(true, Ordering::Release);
                        }
                    }
                }
            }
        })
}

fn parse_gpu_device(line: &[u8]) -> Option<&str> {
    let (_, report) = std::str::from_utf8(line)
        .ok()?
        .split_once(": using device ")?;
    let (device, memory) = report.rsplit_once(" - ")?;
    (memory.trim_end().ends_with("MiB free") && !device.is_empty()).then_some(device)
}

fn gpu_device_matches(device: &str, backend: Compute) -> bool {
    let device = device.to_ascii_lowercase();
    match backend {
        Compute::Hexagon => device.starts_with("htp0"),
        Compute::Metal => device.starts_with("metal") || device.starts_with("mtl"),
        Compute::Cuda => device.starts_with("cuda"),
        Compute::Vulkan => device.starts_with("vulkan"),
        Compute::OpenCl => device.starts_with("opencl") || device.starts_with("gpuopencl"),
        Compute::Rocm => device.starts_with("rocm") || device.starts_with("hip"),
        _ => false,
    }
}

fn embedding_vectors_match(left: &[f32], right: &[f32]) -> bool {
    if left.is_empty() || left.len() != right.len() {
        return false;
    }
    let mut dot = 0.0f64;
    let mut left_norm = 0.0f64;
    let mut right_norm = 0.0f64;
    for (&left, &right) in left.iter().zip(right) {
        let left = f64::from(left);
        let right = f64::from(right);
        dot += left * right;
        left_norm += left * left;
        right_norm += right * right;
    }
    left_norm > 0.0 && right_norm > 0.0 && dot / (left_norm.sqrt() * right_norm.sqrt()) >= 0.995
}

fn parse_gpu_layers(line: &[u8]) -> Option<usize> {
    let line = std::str::from_utf8(line).ok()?;
    let (_, rest) = line.split_once("offloaded ")?;
    let (layers, _) = rest.split_once('/')?;
    layers.trim().parse().ok()
}

struct StreamMarker {
    marker: Vec<u8>,
    tail: VecDeque<u8>,
}

impl StreamMarker {
    fn new(marker: Vec<u8>) -> Self {
        Self {
            marker,
            tail: VecDeque::new(),
        }
    }

    fn feed(&mut self, bytes: &[u8]) -> bool {
        for byte in bytes {
            if self.tail.len() == self.marker.len() {
                self.tail.pop_front();
            }
            self.tail.push_back(*byte);
            if self.tail.len() == self.marker.len()
                && self.tail.iter().copied().eq(self.marker.iter().copied())
            {
                self.tail.clear();
                return true;
            }
        }
        false
    }
}

fn validate_configuration(
    executable: &Path,
    model: &Path,
    flavor: Flavor,
    dimensions: usize,
) -> Result<(), SummaryError> {
    if !executable.is_file() || !model.is_file() {
        return Err(invalid(
            "The local embedding runtime or model file was not found.",
        ));
    }
    if dimensions == 0 || dimensions > MAX_VECTOR_DIMENSIONS {
        return Err(invalid(
            "The embedding dimension is outside the supported range.",
        ));
    }
    if flavor == Flavor::BgeM3 && dimensions != 1024 {
        return Err(invalid("BGE-M3 dense embeddings require 1024 dimensions."));
    }
    Ok(())
}

fn pooling(flavor: Flavor) -> &'static str {
    match flavor {
        Flavor::EmbeddingGemma => "mean",
        Flavor::Qwen3 => "last",
        Flavor::BgeM3 => "cls",
    }
}

fn format_prompt(flavor: Flavor, kind: InputKind, text: &str) -> String {
    match (flavor, kind) {
        (Flavor::EmbeddingGemma, InputKind::Query) => {
            format!("task: search result | query: {text}")
        }
        (Flavor::EmbeddingGemma, InputKind::Passage) => format!("title: none | text: {text}"),
        (Flavor::Qwen3, InputKind::Query) => format!(
            "Instruct: Given a search query, retrieve relevant transcript passages.\nQuery:{text}"
        ),
        (Flavor::Qwen3, InputKind::Passage) => text.to_owned(),
        (Flavor::BgeM3, _) => text.to_owned(),
    }
}

fn parse_response(
    bytes: &[u8],
    expected_count: usize,
    dimensions: usize,
) -> Result<Vec<Vec<f32>>, SummaryError> {
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(invalid(
            "The local embedding server returned too much data.",
        ));
    }
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| invalid("The local embedding server returned invalid JSON."))?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("The local embedding response did not contain vectors."))?;
    if data.len() != expected_count {
        return Err(invalid(
            "The local embedding response had the wrong number of vectors.",
        ));
    }
    let mut vectors = vec![None; expected_count];
    for row in data {
        let index = row
            .get("index")
            .and_then(Value::as_u64)
            .and_then(|index| usize::try_from(index).ok())
            .filter(|index| *index < expected_count)
            .ok_or_else(|| invalid("The local embedding response had an invalid vector index."))?;
        if vectors[index].is_some() {
            return Err(invalid(
                "The local embedding response repeated a vector index.",
            ));
        }
        let raw = row
            .get("embedding")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("The local embedding response contained no vector data."))?;
        if raw.len() < dimensions || raw.len() > MAX_VECTOR_DIMENSIONS {
            return Err(invalid(
                "The local embedding vector had an unexpected dimension.",
            ));
        }
        let mut vector = Vec::with_capacity(dimensions);
        for value in raw.iter().take(dimensions) {
            let number = value
                .as_f64()
                .filter(|number| number.is_finite())
                .ok_or_else(|| invalid("The local embedding vector contained an invalid value."))?;
            let number = number as f32;
            if !number.is_finite() {
                return Err(invalid(
                    "The local embedding vector contained an invalid value.",
                ));
            }
            vector.push(number);
        }
        let norm_squared: f64 = vector.iter().map(|value| f64::from(*value).powi(2)).sum();
        if !norm_squared.is_finite() || norm_squared <= f64::EPSILON {
            return Err(invalid("The local model returned a zero-length embedding."));
        }
        let norm = norm_squared.sqrt();
        for value in &mut vector {
            *value = (f64::from(*value) / norm) as f32;
        }
        vectors[index] = Some(vector);
    }
    vectors
        .into_iter()
        .map(|vector| {
            vector.ok_or_else(|| invalid("The local embedding response omitted a vector."))
        })
        .collect()
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), SummaryError> {
    if cancelled.load(Ordering::Relaxed) {
        Err(SummaryError::Cancelled)
    } else {
        Ok(())
    }
}

fn check_startup(cancelled: &AtomicBool, started: Instant) -> Result<(), SummaryError> {
    check_cancelled(cancelled)?;
    if started.elapsed() > STARTUP_TIMEOUT {
        return Err(SummaryError::Generation(
            "The local embedding model took too long to start.".into(),
        ));
    }
    Ok(())
}

fn check_request(cancelled: &AtomicBool, started: Instant) -> Result<(), SummaryError> {
    check_cancelled(cancelled)?;
    if started.elapsed() > REQUEST_TIMEOUT {
        return Err(SummaryError::Generation(
            "The local embedding request took too long.".into(),
        ));
    }
    Ok(())
}

fn at_file(path: &Path) -> OsString {
    let mut value = OsString::from("@");
    value.push(path);
    value
}

fn isolate_runtime_environment(command: &mut Command) {
    for (key, _) in env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if name.starts_with("LLAMA_")
            || name.starts_with("HF_")
            || name.starts_with("HUGGINGFACE_")
            || matches!(
                name.as_str(),
                "HTTP_PROXY"
                    | "HTTPS_PROXY"
                    | "ALL_PROXY"
                    | "http_proxy"
                    | "https_proxy"
                    | "all_proxy"
                    | "NO_PROXY"
                    | "no_proxy"
            )
        {
            command.env_remove(key);
        }
    }
}

fn invalid(message: &str) -> SummaryError {
    SummaryError::Invalid(message.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nonzero_gpu_layer_offload_report() {
        assert_eq!(
            parse_gpu_layers(b"llama: offloaded 17/33 layers to GPU"),
            Some(17)
        );
        assert_eq!(
            parse_gpu_layers(b"llama: offloaded 0/33 layers to GPU"),
            Some(0)
        );
        assert_eq!(parse_gpu_layers(b"llama: loaded model"), None);
    }

    #[test]
    fn parses_startup_device_identity_without_changing_free_memory() {
        let prefix =
            "llama_model_load_from_file_impl: using device CUDA0 (Test GPU - Board) (0000:01:00.0)";
        let a = format!("{prefix} - 4283 MiB free");
        let b = format!("{prefix} - 1251 MiB free");
        assert_eq!(
            parse_gpu_device(a.as_bytes()),
            Some("CUDA0 (Test GPU - Board) (0000:01:00.0)")
        );
        assert_eq!(
            parse_gpu_device(a.as_bytes()),
            parse_gpu_device(b.as_bytes())
        );
        assert_eq!(parse_gpu_device(b"ggml_cuda_init: found device"), None);
        assert!(gpu_device_matches(
            "MTL0 (Apple M4) (unknown id)",
            Compute::Metal
        ));
        assert!(!gpu_device_matches(
            "Vulkan0 (Test discrete GPU)",
            Compute::Cuda
        ));
    }

    #[test]
    fn embedding_parity_requires_equal_dimensions_and_cosine_similarity() {
        assert!(embedding_vectors_match(&[1.0, 0.0], &[1.0, 0.0001]));
        assert!(!embedding_vectors_match(&[1.0, 0.0], &[0.0, 1.0]));
        assert!(!embedding_vectors_match(&[1.0], &[1.0, 0.0]));
    }

    #[test]
    fn readiness_marker_is_bounded_and_can_cross_read_boundaries() {
        let mut marker = StreamMarker::new(b"listening on 127.0.0.1".to_vec());
        assert!(!marker.feed(b"model metadata and diagnostics"));
        assert!(!marker.feed(b"listening on 127.0."));
        assert!(marker.feed(b"0.1"));
        assert!(marker.tail.is_empty());
    }

    #[test]
    fn retrieval_prompts_match_existing_dotnet_behavior() {
        assert_eq!(
            format_prompt(Flavor::EmbeddingGemma, InputKind::Query, "abc"),
            "task: search result | query: abc"
        );
        assert_eq!(
            format_prompt(Flavor::EmbeddingGemma, InputKind::Passage, "abc"),
            "title: none | text: abc"
        );
        assert_eq!(
            format_prompt(Flavor::Qwen3, InputKind::Query, "abc"),
            "Instruct: Given a search query, retrieve relevant transcript passages.\nQuery:abc"
        );
        assert_eq!(
            format_prompt(Flavor::Qwen3, InputKind::Passage, "abc"),
            "abc"
        );
        assert_eq!(format_prompt(Flavor::BgeM3, InputKind::Query, "abc"), "abc");
        assert_eq!(
            format_prompt(Flavor::BgeM3, InputKind::Passage, "abc"),
            "abc"
        );
    }

    #[test]
    fn returns_vectors_in_index_order_truncated_and_unit_normalized() {
        let response =
            br#"{"data":[{"index":1,"embedding":[0,3,4]},{"index":0,"embedding":[3,4,0]}]}"#;
        let vectors = parse_response(response, 2, 2).unwrap();
        assert_eq!(vectors, vec![vec![0.6, 0.8], vec![0.0, 1.0]]);
    }

    #[test]
    fn rejects_missing_duplicate_nonfinite_zero_and_wrong_shape() {
        for response in [
            br#"{}"#.as_slice(),
            br#"{"data":[{"index":0,"embedding":[0,0]}]}"#,
            br#"{"data":[{"index":0,"embedding":[1]}]}"#,
            br#"{"data":[{"index":2,"embedding":[1,2]}]}"#,
            br#"{"data":[{"index":0,"embedding":[NaN,1]}]}"#,
        ] {
            assert!(parse_response(response, 1, 2).is_err());
        }
        let duplicate =
            br#"{"data":[{"index":0,"embedding":[1,2]},{"index":0,"embedding":[2,1]}]}"#;
        assert!(parse_response(duplicate, 2, 2).is_err());
    }

    #[test]
    fn rejects_bge_dimension_mismatch_and_bounds_input_batches() {
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("llama-server");
        let model = temp.path().join("model.gguf");
        fs::write(&executable, b"synthetic executable").unwrap();
        fs::write(&model, b"synthetic model").unwrap();
        assert!(validate_configuration(&executable, &model, Flavor::BgeM3, 512).is_err());
        assert!(validate_configuration(&executable, &model, Flavor::BgeM3, 1024).is_ok());
        assert_eq!(MAX_BATCH, 8);
        assert_eq!(MAX_INPUT_BYTES, 16 * 1024);
    }

    #[test]
    #[ignore = "requires native llama-server and all three embedding model fixtures"]
    fn native_b10221_embedding_models_return_ordered_normalized_vectors() {
        let server = env::var_os("SONAFOLIO_TEST_EMBEDDING_SERVER")
            .expect("SONAFOLIO_TEST_EMBEDDING_SERVER is required");
        let cases = [
            (
                "EmbeddingGemma",
                "SONAFOLIO_TEST_EMBEDDING_GEMMA",
                Flavor::EmbeddingGemma,
                256,
            ),
            (
                "Qwen3",
                "SONAFOLIO_TEST_EMBEDDING_QWEN3",
                Flavor::Qwen3,
                512,
            ),
            (
                "BGE-M3",
                "SONAFOLIO_TEST_EMBEDDING_BGE_M3",
                Flavor::BgeM3,
                1024,
            ),
        ];
        let inputs = [
            "When will the launch review take place?",
            "How was the release meeting scheduled?",
            "What currently blocks the database migration?",
            "Which backup is needed before migration?",
            "Who welcomed the meeting participants?",
            "Who thanked attendees for joining?",
            "Was the project budget changed?",
            "What happened to the approved budget?",
        ];
        let passages = [
            "The team agreed that the product launch review will take place on Thursday afternoon.",
            "The release discussion will continue on Thursday afternoon.",
            "The database migration is blocked by a missing backup.",
            "A missing backup currently prevents the database migration.",
            "The meeting host welcomed the participants.",
            "The speaker thanked everyone for joining the meeting.",
            "The project budget was approved without changes.",
            "No changes were made to the approved project budget.",
        ];
        for (name, env_name, flavor, dimensions) in cases {
            let model = env::var_os(env_name).unwrap_or_else(|| panic!("{env_name} is required"));
            let mut session = Session::start(
                Path::new(&server),
                Path::new(&model),
                flavor,
                dimensions,
                &AtomicBool::new(false),
            )
            .unwrap_or_else(|error| panic!("{name} server failed: {error}"));
            let cancelled = AtomicBool::new(false);
            let query_vectors = session
                .embed(InputKind::Query, &inputs, &cancelled)
                .unwrap_or_else(|error| panic!("{name} query batch failed: {error}"));
            let passage_vectors = session
                .embed(InputKind::Passage, &passages, &cancelled)
                .unwrap_or_else(|error| panic!("{name} passage batch failed: {error}"));
            assert_eq!(query_vectors.len(), inputs.len());
            assert_eq!(passage_vectors.len(), passages.len());
            for vector in query_vectors.iter().chain(&passage_vectors) {
                assert_eq!(vector.len(), dimensions);
                assert!(vector.iter().all(|value| value.is_finite()));
                let norm = vector
                    .iter()
                    .map(|value| f64::from(*value).powi(2))
                    .sum::<f64>()
                    .sqrt();
                assert!((norm - 1.0).abs() < 1e-4, "{name} vector norm={norm}");
            }
            let paraphrase_score = query_vectors[0]
                .iter()
                .zip(&passage_vectors[0])
                .map(|(left, right)| f64::from(*left) * f64::from(*right))
                .sum::<f64>();
            eprintln!(
                "{name}: vectors={} dimensions={dimensions} normalized=true paraphrase_cosine={paraphrase_score:.5}",
                inputs.len() * 2
            );
            assert!(
                paraphrase_score > 0.55,
                "{name} paraphrase score={paraphrase_score}"
            );
        }
    }

    #[test]
    fn cancellation_and_deadline_are_reported_before_request_work() {
        let cancelled = AtomicBool::new(true);
        assert!(matches!(
            check_cancelled(&cancelled),
            Err(SummaryError::Cancelled)
        ));
        assert!(matches!(
            check_request(
                &AtomicBool::new(false),
                Instant::now() - REQUEST_TIMEOUT - Duration::from_secs(1)
            ),
            Err(SummaryError::Generation(_))
        ));
        assert!(matches!(
            Session::start(
                Path::new("missing"),
                Path::new("missing"),
                Flavor::Qwen3,
                512,
                &cancelled
            ),
            Err(SummaryError::Cancelled)
        ));
    }
}
