//! Isolated local transcription of mono 16 kHz WAV files and streams.
pub mod calibration;
mod calibration_profiles;
mod calibration_usage;
pub mod catalog;
mod download;
pub mod managed_runtime;
pub mod model_storage;
pub mod openvino;
mod parakeet;
mod parakeet_audio;
pub mod runtime_tools;
pub use download::{
    SpeechAccelerator, accelerator_download_bytes, download_assistant_model,
    download_catalog_component, download_model, download_model_with_accelerator,
    verify_embedding_model, verify_speech_model,
};
pub use openvino::OpenVinoDevice;

use serde::Deserialize;
use std::{
    fs::{self, File},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(all(windows, target_arch = "x86_64"))]
mod whisper_server;

pub const PARAKEET_MODEL_ID: &str = "parakeet-tdt-0.6b-v3";

#[derive(Clone)]
pub struct Configuration {
    pub executable: PathBuf,
    pub model: PathBuf,
    pub language: Option<String>,
    pub prompt: Option<String>,
    pub runtime: Runtime,
    /// Alternate local Whisper engines to try after an accelerated invocation fails.
    pub fallbacks: Vec<RuntimeFallback>,
    pub timeout: Duration,
}

#[derive(Clone)]
pub struct RuntimeFallback {
    pub executable: PathBuf,
    pub cpu_only: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Runtime {
    WhisperCpp {
        cpu_only: bool,
    },
    /// Metal remains available for decoder/GPU work; this variant requires a matching
    /// Core ML encoder artifact and only reports `coreml` when whisper.cpp loads it.
    WhisperCppCoreMl,
    /// Ryzen AI's Vitis AI encoder path; decoder execution stays on the CPU.
    WhisperCppVitisAi,
    /// FastFlowLM's isolated Windows Whisper service for AMD XDNA2.
    FastFlowLmWhisper,
    /// Intel OpenVINO GenAI Whisper pipeline on an explicitly selected Intel device.
    WhisperOpenVino {
        device: OpenVinoDevice,
    },
    MlxWhisper,
    Parakeet {
        directory: PathBuf,
    },
}

pub const fn supports_mlx() -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
}

/// A VitisAI build looks for an encoder cache beside the exact Whisper weights file.
pub fn has_vitisai_encoder(weights: &Path) -> bool {
    let Some(stem) = normalized_whisper_stem(weights) else {
        return false;
    };
    let mut name = stem.to_os_string();
    name.push("-encoder-vitisai.rai");
    let path = weights.with_file_name(&name);
    let Some(expected_bytes) = catalog::artifacts()
        .iter()
        .find(|artifact| artifact.file == name.to_string_lossy())
        .map(|artifact| artifact.bytes)
    else {
        return false;
    };
    fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.file_type().is_file() && metadata.len() == expected_bytes)
}

/// A Core ML bundle is associated by its canonical model name, independent of
/// whether the selected ggml weights are quantized.
pub fn has_coreml_encoder(weights: &Path) -> bool {
    let Some(stem) = normalized_whisper_stem(weights) else {
        return false;
    };
    let mut name = stem;
    name.push("-encoder.mlmodelc");
    let directory = weights.with_file_name(name);
    let regular_file = |path: PathBuf| {
        fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
    };
    fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.file_type().is_dir())
        && regular_file(directory.join("model.mil"))
        && regular_file(directory.join("coremldata.bin"))
}

fn normalized_whisper_stem(weights: &Path) -> Option<std::ffi::OsString> {
    let stem = weights.file_stem()?.to_str()?;
    let stem = ["-q8_0", "-q5_1", "-q5_0", "-q4_1", "-q4_0"]
        .iter()
        .find_map(|suffix| stem.strip_suffix(suffix))
        .unwrap_or(stem);
    Some(stem.into())
}

#[derive(Debug)]
pub struct Segment {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
}
#[derive(Debug)]
pub struct Transcript {
    pub segments: Vec<Segment>,
    pub language: Option<String>,
    pub backend: String,
    pub weights_file: String,
    pub model: String,
}

/// A clear repeated boundary includes at least two words from a shared audio context.
pub fn strip_duplicate_prefix(previous: &str, current: &str, limit: usize) -> String {
    fn normalize(word: &str) -> Option<String> {
        let word = word.trim_matches(|character: char| !character.is_alphanumeric());
        (!word.is_empty()).then(|| word.to_lowercase())
    }
    let previous_words: Vec<_> = previous
        .split_whitespace()
        .rev()
        .filter_map(normalize)
        .take(limit)
        .collect();
    let current_words: Vec<_> = current
        .split_whitespace()
        .enumerate()
        .filter_map(|(index, word)| normalize(word).map(|word| (index, word)))
        .take(limit)
        .collect();
    let maximum = previous_words.len().min(current_words.len());
    let overlap = (2..=maximum).rev().find(|&count| {
        previous_words[..count]
            .iter()
            .rev()
            .eq(current_words[..count].iter().map(|(_, word)| word))
    });
    match overlap {
        Some(overlap) => current
            .split_whitespace()
            .skip(current_words[overlap - 1].0 + 1)
            .skip_while(|word| !word.chars().any(char::is_alphanumeric))
            .collect::<Vec<_>>()
            .join(" "),
        None => current.to_owned(),
    }
}

#[derive(Deserialize)]
struct Output {
    transcription: Vec<OutputSegment>,
    result: Option<ResultInfo>,
}
#[derive(Deserialize)]
struct ResultInfo {
    language: Option<String>,
}
#[derive(Deserialize)]
struct OutputSegment {
    text: String,
    offsets: Offsets,
}
#[derive(Deserialize)]
struct Offsets {
    from: u64,
    to: u64,
}

/// Run the chosen local runtime against a normalized WAV file.
pub fn transcribe(config: &Configuration, wav_path: &Path) -> io::Result<Transcript> {
    transcribe_with_cancel(config, wav_path, &AtomicBool::new(false))
}

/// Cancellation terminates and reaps the helper before returning.
pub fn transcribe_with_cancel(
    config: &Configuration,
    wav_path: &Path,
    cancelled: &AtomicBool,
) -> io::Result<Transcript> {
    Transcriber::new(config).transcribe_file(wav_path, cancelled)
}

/// Send a PCM WAV directly to the local runtime, without creating an audio file.
pub fn transcribe_wav_bytes_with_cancel(
    config: &Configuration,
    wav: Vec<u8>,
    cancelled: &AtomicBool,
) -> io::Result<Transcript> {
    Transcriber::new(config).transcribe_wav_bytes(wav, cancelled)
}

#[derive(Clone, Copy)]
enum Input<'a> {
    File(&'a Path),
    Pipe(&'a Arc<[u8]>),
}

impl Input<'_> {
    fn wav_duration_ms(self) -> Option<u64> {
        fn length<R: Read>(reader: hound::WavReader<R>) -> Option<u64> {
            u64::from(reader.duration())
                .checked_mul(1000)?
                .checked_div(u64::from(reader.spec().sample_rate))
        }
        match self {
            Self::File(path) => length(hound::WavReader::open(path).ok()?),
            Self::Pipe(bytes) => length(hound::WavReader::new(&bytes[..]).ok()?),
        }
    }
}

/// Keeps the selected local model loaded when the runtime supports repeated requests.
pub struct Transcriber<'a> {
    config: &'a Configuration,
    parakeet: Option<parakeet::ParakeetSession>,
    fastflowlm: Option<managed_runtime::fastflowlm::Session>,
}

impl<'a> Transcriber<'a> {
    pub fn new(config: &'a Configuration) -> Self {
        Self {
            config,
            parakeet: None,
            fastflowlm: None,
        }
    }

    pub fn transcribe_file(
        &mut self,
        path: &Path,
        cancelled: &AtomicBool,
    ) -> io::Result<Transcript> {
        if matches!(self.config.runtime, Runtime::Parakeet { .. }) {
            return self.transcribe_parakeet(BufReader::new(File::open(path)?), cancelled);
        }
        if matches!(self.config.runtime, Runtime::FastFlowLmWhisper) {
            return self.transcribe_fastflowlm(Input::File(path), cancelled);
        }
        transcribe_whisper(self.config, Input::File(path), cancelled)
    }

    pub fn transcribe_wav_bytes(
        &mut self,
        wav: Vec<u8>,
        cancelled: &AtomicBool,
    ) -> io::Result<Transcript> {
        if matches!(self.config.runtime, Runtime::Parakeet { .. }) {
            return self.transcribe_parakeet(wav.as_slice(), cancelled);
        }
        if matches!(self.config.runtime, Runtime::FastFlowLmWhisper) {
            let wav: Arc<[u8]> = Arc::from(wav);
            return self.transcribe_fastflowlm(Input::Pipe(&wav), cancelled);
        }
        transcribe_whisper(self.config, Input::Pipe(&Arc::from(wav)), cancelled)
    }

    fn transcribe_fastflowlm(
        &mut self,
        input: Input<'_>,
        cancelled: &AtomicBool,
    ) -> io::Result<Transcript> {
        let duration = input.wav_duration_ms();
        let started = Instant::now();
        let result = if self.config.timeout.is_zero() {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "transcription timeout must be positive",
            ))
        } else if cancelled.load(Ordering::Relaxed) {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "transcription cancelled",
            ))
        } else {
            let startup = if self.fastflowlm.is_none() {
                managed_runtime::fastflowlm::Session::start(
                    &self.config.executable,
                    &self.config.model,
                    self.config.timeout,
                    cancelled,
                )
                .map(|session| self.fastflowlm = Some(session))
            } else {
                Ok(())
            };
            startup.and_then(|()| {
                let remaining = self.config.timeout.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    Err(timeout(&self.config.runtime))
                } else {
                    self.transcribe_fastflowlm_session(input, duration, remaining, cancelled)
                }
            })
        };
        match result {
            Ok(transcript) => Ok(transcript),
            Err(error)
                if !matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::TimedOut
                ) && !self.config.fallbacks.is_empty() =>
            {
                self.fastflowlm.take();
                let mut failures = vec![format!("FastFlowLM: {error}")];
                for fallback in self.config.fallbacks.iter().take(2) {
                    let config = Configuration {
                        executable: fallback.executable.clone(),
                        model: self.config.model.clone(),
                        language: self.config.language.clone(),
                        prompt: self.config.prompt.clone(),
                        runtime: Runtime::WhisperCpp {
                            cpu_only: fallback.cpu_only,
                        },
                        fallbacks: Vec::new(),
                        timeout: self.config.timeout,
                    };
                    match transcribe_whisper(&config, input, cancelled) {
                        Ok(transcript) => return Ok(transcript),
                        Err(next)
                            if matches!(
                                next.kind(),
                                io::ErrorKind::Interrupted | io::ErrorKind::TimedOut
                            ) =>
                        {
                            return Err(next);
                        }
                        Err(next) => failures.push(next.to_string()),
                    }
                }
                Err(io::Error::other(failures.join(". ")))
            }
            Err(error) => {
                self.fastflowlm.take();
                Err(error)
            }
        }
    }

    fn transcribe_fastflowlm_session(
        &mut self,
        input: Input<'_>,
        duration: Option<u64>,
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> io::Result<Transcript> {
        let session = self
            .fastflowlm
            .as_mut()
            .expect("FastFlowLM session started");
        match input {
            Input::File(path) => session.transcribe_file(
                path,
                duration,
                self.config.language.as_deref(),
                self.config.prompt.as_deref(),
                timeout,
                cancelled,
            ),
            Input::Pipe(bytes) => session.transcribe_bytes(
                bytes,
                duration,
                self.config.language.as_deref(),
                self.config.prompt.as_deref(),
                timeout,
                cancelled,
            ),
        }
    }

    fn transcribe_parakeet(
        &mut self,
        audio: impl Read,
        cancelled: &AtomicBool,
    ) -> io::Result<Transcript> {
        let started = Instant::now();
        let time_left = || parakeet_time_left(self.config, started, cancelled);
        time_left()?;
        let mut session = self.parakeet.take();
        let segments = parakeet_audio::transcribe(audio, |samples| {
            if session.is_none() {
                session = Some(load_parakeet(self.config, started, cancelled)?);
            }
            session.as_mut().expect("model session is ready").decode(
                samples,
                time_left()?,
                cancelled,
            )
        })?;
        self.parakeet = session;
        Ok(Transcript {
            segments,
            language: None,
            backend: "cpu".into(),
            weights_file: self
                .config
                .model
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            model: PARAKEET_MODEL_ID.into(),
        })
    }
}

fn load_parakeet(
    config: &Configuration,
    started: Instant,
    cancelled: &AtomicBool,
) -> io::Result<parakeet::ParakeetSession> {
    let Runtime::Parakeet { directory } = &config.runtime else {
        unreachable!("only the Parakeet runtime loads this model");
    };
    download::verify_parakeet(&config.model, cancelled)?;
    parakeet::ParakeetSession::new(
        &config.executable,
        directory,
        &config.model,
        parakeet_time_left(config, started, cancelled)?,
        cancelled,
    )
}

fn parakeet_time_left(
    config: &Configuration,
    started: Instant,
    cancelled: &AtomicBool,
) -> io::Result<Duration> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "transcription cancelled",
        ));
    }
    let remaining = config
        .timeout
        .saturating_sub(started.elapsed())
        .min(Duration::from_secs(120));
    if remaining.is_zero() {
        return Err(timeout(&config.runtime));
    }
    Ok(remaining)
}

fn transcribe_whisper(
    config: &Configuration,
    input: Input<'_>,
    cancelled: &AtomicBool,
) -> io::Result<Transcript> {
    if config.timeout.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "transcription timeout must be positive",
        ));
    }
    let started = Instant::now();
    let mut result = transcribe_once(config, input, cancelled, started, None);
    if matches!(
        config.runtime,
        Runtime::WhisperCpp { cpu_only: true } | Runtime::MlxWhisper | Runtime::Parakeet { .. }
    ) {
        return result;
    }
    let mut failures = Vec::new();
    for fallback in config.fallbacks.iter().take(2) {
        match result {
            Err(error)
                if matches!(error.kind(), io::ErrorKind::Other | io::ErrorKind::NotFound) =>
            {
                failures.push(error.to_string());
            }
            result => return result,
        }
        let fallback = Configuration {
            executable: fallback.executable.clone(),
            model: config.model.clone(),
            language: config.language.clone(),
            prompt: config.prompt.clone(),
            runtime: Runtime::WhisperCpp {
                cpu_only: fallback.cpu_only,
            },
            fallbacks: Vec::new(),
            timeout: config.timeout,
        };
        result = transcribe_once(&fallback, input, cancelled, started, None);
    }
    result.map_err(|error| {
        if failures.is_empty()
            || matches!(
                error.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::TimedOut
            )
        {
            return error;
        }
        failures.push(error.to_string());
        io::Error::other(failures.join(". "))
    })
}

fn transcribe_once(
    config: &Configuration,
    input: Input<'_>,
    cancelled: &AtomicBool,
    started: Instant,
    mut calibration: Option<&mut calibration::Probe>,
) -> io::Result<Transcript> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "transcription cancelled",
        ));
    }
    if started.elapsed() >= config.timeout {
        return Err(timeout(&config.runtime));
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if matches!(config.runtime, Runtime::WhisperCpp { .. })
        && config
            .executable
            .file_name()
            .is_some_and(|name| name == "whisper-server.exe")
    {
        return whisper_server::transcribe(config, input, cancelled, started, calibration);
    }
    let tmp = tempfile::tempdir()?;
    let output = tmp.path().join("transcript.json");
    let diagnostics = tmp.path().join("stderr.txt");
    let (path, stdin) = match input {
        Input::File(path) => (path, Stdio::null()),
        Input::Pipe(_) => (Path::new("-"), Stdio::piped()),
    };
    let (mut command, weights_file, model) = command_for(config, path, &output)?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::from(File::create(&diagnostics)?))
        .spawn()?;
    let written = if let Input::Pipe(wav) = input {
        let wav = Arc::clone(wav);
        let mut stdin = child.stdin.take().expect("requested child stdin pipe");
        let (sender, written) = mpsc::sync_channel(1);
        if let Err(error) = thread::Builder::new()
            .name("sonafolio-speech-input".into())
            .spawn(move || {
                let result = stdin.write_all(&wav);
                drop(stdin);
                let _ = sender.send(result);
            })
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Some(written)
    } else {
        None
    };
    loop {
        if cancelled.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "transcription cancelled",
            ));
        }
        if let Some(probe) = calibration.as_deref_mut() {
            probe.usage.sample(&child);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(io::Error::other(format!(
                        "{} failed with {status}",
                        config.runtime.label()
                    )));
                }
                break;
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
        if started.elapsed() >= config.timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(timeout(&config.runtime));
        }
        thread::sleep(Duration::from_millis(50));
    }
    if let Some(written) = written {
        // A custom helper may inherit stdin into another process. Keep that
        // possibility from blocking a transcription that already exited.
        written
            .recv_timeout(Duration::from_millis(100))
            .map_err(|_| io::Error::other("The runtime did not consume the audio input."))??;
    }
    let mut log = Vec::new();
    if let Ok(file) = File::open(diagnostics) {
        let _ = file.take(64 * 1024).read_to_end(&mut log);
    }
    let log = String::from_utf8_lossy(&log);
    if let Runtime::WhisperOpenVino { device } = &config.runtime
        && !log.lines().any(|line| {
            line.trim() == format!("sonafolio-openvino: executed on {}", device.argument())
        })
    {
        return Err(io::Error::other(
            "OpenVINO did not confirm the requested accelerator device.",
        ));
    }
    let result: Output = serde_json::from_reader(File::open(output)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let duration = input.wav_duration_ms();
    let mut segments = Vec::new();
    for item in result.transcription {
        if item.offsets.to < item.offsets.from {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid transcription timestamps",
            ));
        }
        // Whisper can emit its padded 30-second window for a much shorter source.
        let end_ms = duration.map_or(item.offsets.to, |ms| ms.min(item.offsets.to));
        if duration.is_some_and(|ms| item.offsets.from >= ms) {
            continue;
        }
        segments.push(Segment {
            text: item.text,
            start_ms: item.offsets.from,
            end_ms,
        });
    }
    if let Some(probe) = calibration {
        probe.load_seconds = calibration::reported_load_seconds(&log);
    }
    Ok(Transcript {
        segments,
        language: result.result.and_then(|r| r.language),
        backend: observed_backend(&config.runtime, &log).into(),
        weights_file,
        model,
    })
}

fn timeout(runtime: &Runtime) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("{} timed out", runtime.label()),
    )
}

fn observed_backend(runtime: &Runtime, log: &str) -> &'static str {
    if *runtime == Runtime::MlxWhisper {
        return "mlx";
    }
    let mut backend = if *runtime == (Runtime::WhisperCpp { cpu_only: true })
        || *runtime == Runtime::WhisperCppVitisAi
    {
        "cpu"
    } else {
        "unknown"
    };
    if let Runtime::WhisperOpenVino { device } = runtime {
        return if log.lines().any(|line| {
            line.trim() == format!("sonafolio-openvino: executed on {}", device.argument())
        }) {
            device.backend()
        } else {
            "unknown"
        };
    }
    for line in log.lines() {
        let line = line.trim_start();
        if line.starts_with("whisper_init_state: ANEForge encoder loaded")
            || line.starts_with("whisper_init_state: Vitis AI encoder")
                && line.ends_with("model loaded")
        {
            return "npu";
        }
        if line.starts_with("whisper_init_state: Core ML model loaded") {
            return "coreml";
        }
        let Some(info) = line.strip_prefix("whisper_backend_init_gpu: ") else {
            continue;
        };
        if info == "no GPU found" || info.starts_with("failed to initialize ") {
            backend = "cpu";
        } else if let Some(device) = info
            .strip_prefix("using ")
            .and_then(|value| value.strip_suffix(" backend"))
        {
            let name = device.to_ascii_lowercase();
            backend = ["vulkan", "cuda", "rocm", "metal", "opencl", "sycl", "cpu"]
                .into_iter()
                .find(|candidate| name.starts_with(candidate))
                .unwrap_or("unknown");
        }
    }
    backend
}

impl Runtime {
    pub fn supports_vocabulary_prompt(&self) -> bool {
        !matches!(self, Self::Parakeet { .. })
    }

    fn label(&self) -> &'static str {
        match self {
            Self::WhisperCpp { .. } => "Whisper.cpp",
            Self::WhisperCppCoreMl => "Whisper.cpp Core ML",
            Self::WhisperCppVitisAi => "Whisper.cpp Ryzen AI",
            Self::FastFlowLmWhisper => "FastFlowLM Whisper (Ryzen AI 400 NPU)",
            Self::WhisperOpenVino {
                device: OpenVinoDevice::Npu,
            } => "OpenVINO NPU",
            Self::WhisperOpenVino {
                device: OpenVinoDevice::Gpu,
            } => "OpenVINO GPU",
            Self::MlxWhisper => "MLX Whisper",
            Self::Parakeet { .. } => "Parakeet",
        }
    }
}

fn whisper_model_identity(path: &Path) -> (String, String) {
    let weights = path.file_name().unwrap_or_default().to_string_lossy();
    let stem = weights.strip_suffix(".bin").unwrap_or(&weights);
    let stem = stem.strip_prefix("ggml-").unwrap_or(stem);
    let model = ["-q8_0", "-q5_1", "-q5_0", "-q4_1", "-q4_0"]
        .iter()
        .find_map(|suffix| stem.strip_suffix(suffix))
        .unwrap_or(stem)
        .to_owned();
    (weights.into_owned(), model)
}

fn command_for(
    config: &Configuration,
    wav: &Path,
    output: &Path,
) -> io::Result<(Command, String, String)> {
    let mut command = Command::new(&config.executable);
    let selected = config
        .model
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    match &config.runtime {
        Runtime::WhisperCpp { .. } | Runtime::WhisperCppCoreMl | Runtime::WhisperCppVitisAi => {
            command
                .arg("-m")
                .arg(&config.model)
                .arg("-f")
                .arg(wav)
                .args(["-oj", "-of"])
                .arg(output.with_extension(""))
                .arg("-l")
                .arg(config.language.as_deref().unwrap_or("auto"));
            if let Some(prompt) = &config.prompt {
                command.arg("--prompt").arg(prompt);
            }
            if matches!(
                config.runtime,
                Runtime::WhisperCpp { cpu_only: true } | Runtime::WhisperCppVitisAi
            ) {
                command.arg("-ng");
            }
            let (weights, model) = whisper_model_identity(&config.model);
            Ok((command, weights, model))
        }
        Runtime::MlxWhisper => {
            if !supports_mlx() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "MLX Whisper requires Apple Silicon macOS.",
                ));
            }
            let directory = config.model.canonicalize()?;
            if !directory.join("config.json").is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Choose a local MLX Whisper model folder containing config.json.",
                ));
            }
            let mut candidates = ["model.safetensors", "weights.safetensors", "weights.npz"]
                .into_iter()
                .filter(|name| directory.join(name).is_file());
            let weights_file = candidates.next().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "The model folder has no MLX Whisper weights.",
                )
            })?;
            // Some releases of mlx-whisper use a different priority for these filenames.
            if candidates.next().is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Choose an MLX model folder with one weights file.",
                ));
            }
            command
                .args(["-I", "-c", include_str!("mlx_whisper.py")])
                .arg(wav)
                .arg(directory)
                .arg(output)
                .arg(config.language.as_deref().unwrap_or(""))
                .arg(config.prompt.as_deref().unwrap_or(""))
                .env("HF_HUB_OFFLINE", "1")
                .env("HF_HUB_DISABLE_TELEMETRY", "1");
            Ok((command, weights_file.into(), selected.into_owned()))
        }
        Runtime::WhisperOpenVino { device } => {
            if !openvino::model_is_installed(&config.model) {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "Download the matching OpenVINO Whisper model before transcribing.",
                ));
            }
            let script = config
                .executable
                .parent()
                .filter(|path| path.is_absolute())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "OpenVINO Python path must be absolute.",
                    )
                })?
                .join("sonafolio_openvino.py");
            if !config.executable.is_file() || !script.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "The bundled Intel OpenVINO runtime is unavailable.",
                ));
            }
            let model = openvino::model_directory(&config.model)?.canonicalize()?;
            if !model.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Choose an installed OpenVINO Whisper model folder.",
                ));
            }
            command
                .args(["-I", "-B"])
                .arg(script)
                .args(["--device", device.argument(), "--model"])
                .arg(&model)
                .args(["--input"])
                .arg(wav)
                .args(["--output"])
                .arg(output);
            let language = match config.language.as_deref() {
                Some("en") => "en",
                Some("fr") => "fr",
                _ => "auto",
            };
            command.args(["--language", language]);
            if let Some(prompt) = &config.prompt {
                command.args(["--prompt", prompt]);
            }
            Ok((
                command,
                selected.into_owned(),
                openvino::model_name(&config.model)?.to_owned(),
            ))
        }
        Runtime::Parakeet { .. } => unreachable!("Parakeet uses the persistent speech helper"),
        Runtime::FastFlowLmWhisper => unreachable!("FastFlowLM uses its private server session"),
    }
}

#[cfg(test)]
mod accelerator_tests {
    use super::*;

    #[test]
    fn encoder_sidecars_normalize_quantized_model_names() {
        let directory = tempfile::tempdir().unwrap();
        let weights = directory.path().join("ggml-base-q8_0.bin");
        let rai = directory.path().join("ggml-base-encoder-vitisai.rai");
        let file = File::create(&rai).unwrap();
        file.set_len(
            catalog::artifacts()
                .iter()
                .find(|artifact| artifact.id == "whisper-vitisai-base")
                .unwrap()
                .bytes,
        )
        .unwrap();
        assert!(has_vitisai_encoder(&weights));
        fs::remove_file(rai).unwrap();
        let coreml = directory.path().join("ggml-base-encoder.mlmodelc");
        fs::create_dir(&coreml).unwrap();
        File::create(coreml.join("model.mil")).unwrap();
        File::create(coreml.join("coremldata.bin")).unwrap();
        assert!(has_coreml_encoder(&weights));
    }

    #[test]
    fn observed_backend_requires_an_accelerator_load_confirmation() {
        assert_eq!(observed_backend(&Runtime::WhisperCppCoreMl, ""), "unknown");
        assert_eq!(
            observed_backend(
                &Runtime::WhisperCppCoreMl,
                "whisper_init_state: Core ML model loaded"
            ),
            "coreml"
        );
        assert_eq!(
            observed_backend(
                &Runtime::WhisperCppVitisAi,
                "whisper_init_state: Vitis AI encoder /models/ggml-base-encoder-vitisai.rai model loaded"
            ),
            "npu"
        );
    }
}
