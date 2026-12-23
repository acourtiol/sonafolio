//! Isolated local transcription of mono 16 kHz WAV files and streams.
pub mod calibration;
mod calibration_profiles;
mod calibration_usage;
pub mod catalog;
mod download;
#[cfg(target_os = "linux")]
mod linux_process_socket;
pub mod managed_runtime;
pub mod model_storage;
mod offline;
pub mod openvino;
mod parakeet;
mod parakeet_audio;
mod publisher_models;
pub mod routing;
pub mod runtime_tools;
pub use download::{
    SpeechAccelerator, accelerator_download_bytes, download_assistant_model,
    download_catalog_component, download_model, download_model_with_accelerator,
    refresh_whisper_model, stage_pinned, verify_embedding_model, verify_speech_model,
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

#[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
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
    /// FastFlowLM's isolated Whisper service for AMD XDNA2.
    FastFlowLmWhisper {
        /// Compatible Whisper.cpp weights for a separate, optional fallback.
        fallback_model: Option<PathBuf>,
    },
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
    /// GGML initialization evidence can coexist with a separate Core ML encoder.
    pub initialized_ggml_backend: Option<&'static str>,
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
    fallback: Option<Configuration>,
    parakeet: Option<parakeet::ParakeetSession>,
    fastflowlm: Option<managed_runtime::fastflowlm::Session>,
}

#[derive(Default)]
struct DecodeControl<'a> {
    offline: bool,
    retry: bool,
    windowed: bool,
    extra_files: &'a [PathBuf],
    extra_results: Vec<Transcript>,
    progress: Option<&'a mut dyn FnMut(u8)>,
}

impl DecodeControl<'_> {
    fn configure_whisper(
        &self,
        command: &mut Command,
        config: &Configuration,
        cancelled: &AtomicBool,
    ) {
        if self.offline {
            // CLI builds share --max-context with whisper-server. A positive first-pass
            // budget lets vocabulary prompts work while bounding decoded history.
            command.args([
                "--max-context",
                if config.prompt.is_some() && !self.retry {
                    "128"
                } else {
                    "0"
                },
            ]);
            if self.retry {
                command.arg("--no-fallback");
            } else if !self.windowed
                && let Some(vad) = download::verified_whisper_vad(&config.model, cancelled)
            {
                command
                    .args(["--vad", "--vad-speech-pad-ms", "160", "--vad-model"])
                    .arg(vad);
            }
        }
    }
}

impl<'a> Transcriber<'a> {
    pub fn new(config: &'a Configuration) -> Self {
        Self {
            config,
            fallback: None,
            parakeet: None,
            fastflowlm: None,
        }
    }

    pub fn transcribe_file(
        &mut self,
        path: &Path,
        cancelled: &AtomicBool,
    ) -> io::Result<Transcript> {
        self.transcribe_input(Input::File(path), cancelled, &mut DecodeControl::default())
    }

    /// Bounds decoder history for long-form files on Whisper.cpp and reports native progress
    /// where available. Retries reset history and sample only at the initial temperature.
    pub fn transcribe_offline_file(
        &mut self,
        path: &Path,
        cancelled: &AtomicBool,
        retry: bool,
        progress: &mut dyn FnMut(u8),
    ) -> io::Result<Transcript> {
        if self.config.language.is_none()
            && matches!(
                self.config.runtime,
                Runtime::WhisperCpp { .. } | Runtime::WhisperCppCoreMl
            )
            && let Some(result) = self.transcribe_offline_windows(path, cancelled, retry, progress)
        {
            return result;
        }
        self.transcribe_input(
            Input::File(path),
            cancelled,
            &mut DecodeControl {
                offline: true,
                retry,
                progress: Some(progress),
                ..Default::default()
            },
        )
    }

    fn transcribe_input(
        &mut self,
        input: Input<'_>,
        cancelled: &AtomicBool,
        control: &mut DecodeControl<'_>,
    ) -> io::Result<Transcript> {
        if matches!(self.config.runtime, Runtime::Parakeet { .. }) {
            return match input {
                Input::File(path) => {
                    self.transcribe_parakeet(BufReader::new(File::open(path)?), cancelled)
                }
                Input::Pipe(bytes) => self.transcribe_parakeet(&bytes[..], cancelled),
            };
        }
        if self.fallback.is_none()
            && matches!(self.config.runtime, Runtime::FastFlowLmWhisper { .. })
        {
            return self.transcribe_fastflowlm(input, cancelled, control);
        }
        transcribe_whisper(self.config, input, cancelled, &mut self.fallback, control)
    }

    pub fn transcribe_wav_bytes(
        &mut self,
        wav: Vec<u8>,
        cancelled: &AtomicBool,
    ) -> io::Result<Transcript> {
        let wav = Arc::from(wav);
        self.transcribe_input(Input::Pipe(&wav), cancelled, &mut DecodeControl::default())
    }

    fn transcribe_fastflowlm(
        &mut self,
        input: Input<'_>,
        cancelled: &AtomicBool,
        control: &mut DecodeControl<'_>,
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
        let fallback_model = match &self.config.runtime {
            Runtime::FastFlowLmWhisper { fallback_model } => fallback_model.as_ref(),
            _ => None,
        };
        match result {
            Ok(transcript) => Ok(transcript),
            Err(error)
                if !matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::TimedOut
                ) && !self.config.fallbacks.is_empty()
                    && fallback_model.is_some() =>
            {
                self.fastflowlm.take();
                let mut failures = vec![format!("FastFlowLM: {error}")];
                let fallback_model = fallback_model.expect("Whisper fallback model checked");
                for (index, fallback) in self.config.fallbacks.iter().enumerate() {
                    let remaining = self.config.timeout.saturating_sub(started.elapsed());
                    if remaining.is_zero() {
                        return Err(timeout(&self.config.runtime));
                    }
                    let mut config = fallback_configuration(self.config, fallback, fallback_model);
                    config.timeout = remaining;
                    match transcribe_whisper(&config, input, cancelled, &mut None, control) {
                        Ok(transcript) => {
                            config.fallbacks = remaining_fallbacks(self.config, index);
                            config.timeout = self.config.timeout;
                            self.fallback = Some(config);
                            return Ok(transcript);
                        }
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
            initialized_ggml_backend: None,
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
    active_fallback: &mut Option<Configuration>,
    control: &mut DecodeControl<'_>,
) -> io::Result<Transcript> {
    let config = active_fallback.as_ref().unwrap_or(config);
    if config.timeout.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "transcription timeout must be positive",
        ));
    }
    let started = Instant::now();
    let mut result = transcribe_once_with_control(config, input, cancelled, started, None, control);
    if matches!(
        config.runtime,
        Runtime::WhisperCpp { cpu_only: true } | Runtime::MlxWhisper | Runtime::Parakeet { .. }
    ) {
        return result;
    }
    let mut failures = Vec::new();
    for (index, fallback) in config.fallbacks.iter().enumerate() {
        match result {
            Err(error)
                if matches!(error.kind(), io::ErrorKind::Other | io::ErrorKind::NotFound) =>
            {
                failures.push(error.to_string());
            }
            result => return result,
        }
        let mut fallback = fallback_configuration(config, fallback, &config.model);
        result = transcribe_once_with_control(&fallback, input, cancelled, started, None, control);
        if result.is_ok() {
            // Avoid restarting a failing driver for each remaining caption window.
            fallback.fallbacks = remaining_fallbacks(config, index);
            *active_fallback = Some(fallback);
            return result;
        }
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

fn fallback_configuration(
    config: &Configuration,
    fallback: &RuntimeFallback,
    model: &Path,
) -> Configuration {
    Configuration {
        executable: fallback.executable.clone(),
        model: model.to_owned(),
        language: config.language.clone(),
        prompt: config.prompt.clone(),
        runtime: Runtime::WhisperCpp {
            cpu_only: fallback.cpu_only,
        },
        fallbacks: Vec::new(),
        timeout: config.timeout,
    }
}

fn remaining_fallbacks(config: &Configuration, tried: usize) -> Vec<RuntimeFallback> {
    config.fallbacks.iter().skip(tried + 1).cloned().collect()
}

fn transcribe_once(
    config: &Configuration,
    input: Input<'_>,
    cancelled: &AtomicBool,
    started: Instant,
    calibration: Option<&mut calibration::Probe>,
) -> io::Result<Transcript> {
    transcribe_once_with_control(
        config,
        input,
        cancelled,
        started,
        calibration,
        &mut DecodeControl::default(),
    )
}

fn transcribe_once_with_control(
    config: &Configuration,
    input: Input<'_>,
    cancelled: &AtomicBool,
    started: Instant,
    mut calibration: Option<&mut calibration::Probe>,
    control: &mut DecodeControl<'_>,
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
    #[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
    if matches!(config.runtime, Runtime::WhisperCpp { .. })
        && config.executable.file_name().is_some_and(|name| {
            name == if cfg!(windows) {
                "whisper-server.exe"
            } else {
                "whisper-server"
            }
        })
    {
        return whisper_server::transcribe(config, input, cancelled, started, calibration, control);
    }
    let tmp = tempfile::tempdir()?;
    let output = tmp.path().join("transcript.json");
    let diagnostics = tmp.path().join("stderr.txt");
    let (path, stdin) = match input {
        Input::File(path) => (path, Stdio::null()),
        Input::Pipe(_) => (Path::new("-"), Stdio::piped()),
    };
    let (mut command, weights_file, model) = command_for(config, path, &output)?;
    let whisper_cli = matches!(
        config.runtime,
        Runtime::WhisperCpp { .. } | Runtime::WhisperCppCoreMl
    );
    if whisper_cli {
        control.configure_whisper(&mut command, config, cancelled);
        for (i, file) in control.extra_files.iter().enumerate() {
            command
                .arg("-f")
                .arg(file)
                .arg("-of")
                .arg(tmp.path().join(i.to_string()));
        }
    }
    let stderr = File::create_new(&diagnostics)?;
    let progress_log = if whisper_cli && control.progress.is_some() {
        command.arg("--print-progress");
        Some(File::open(&diagnostics)?)
    } else {
        None
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr))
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
    let mut progress_log = progress_log.zip(control.progress.as_deref_mut());
    let mut progress_lines = Vec::new();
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
        if let Some((log, progress)) = progress_log.as_mut() {
            read_whisper_progress(log, &mut progress_lines, progress);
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
    if let Some(probe) = calibration {
        probe.load_seconds = calibration::reported_load_seconds(&log);
    }
    let read = |output: PathBuf, input: Input<'_>| -> io::Result<Transcript> {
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
        Ok(Transcript {
            segments,
            language: result.result.and_then(|r| r.language),
            backend: observed_backend(&config.runtime, &log).into(),
            initialized_ggml_backend: initialized_ggml_backend(&log),
            weights_file: weights_file.clone(),
            model: model.clone(),
        })
    };
    let first = read(output, input)?;
    for (i, file) in control.extra_files.iter().enumerate() {
        control.extra_results.push(read(
            tmp.path().join(format!("{i}.json")),
            Input::File(file),
        )?);
    }
    Ok(first)
}

fn read_whisper_progress(log: &mut File, pending: &mut Vec<u8>, report: &mut dyn FnMut(u8)) {
    let _ = log.take(8 * 1024).read_to_end(pending);
    if let Some(end) = pending.iter().rposition(|byte| *byte == b'\n') {
        for line in pending[..end].split(|byte| *byte == b'\n') {
            if let Some(percent) = std::str::from_utf8(line)
                .ok()
                .and_then(|line| {
                    line.trim()
                        .strip_prefix("whisper_print_progress_callback: progress =")
                })
                .and_then(|value| value.strip_suffix('%'))
                .and_then(|value| value.trim().parse::<u8>().ok())
                .filter(|value| *value <= 100)
            {
                report(percent);
            }
        }
        pending.drain(..=end);
    }
    if pending.len() >= 8 * 1024 {
        pending.clear();
    }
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
    if let Runtime::WhisperOpenVino { device } = runtime {
        return if log.lines().any(|line| {
            line.trim() == format!("sonafolio-openvino: executed on {}", device.argument())
        }) {
            device.backend()
        } else {
            "unknown"
        };
    }
    if log
        .lines()
        .any(|line| line.trim() == "whisper_init_state: ANEForge encoder loaded")
    {
        return "npu";
    }
    if log.lines().any(|line| {
        line.trim_start()
            .starts_with("whisper_init_state: Core ML model loaded")
    }) {
        return "coreml";
    }
    initialized_ggml_backend(log).unwrap_or_else(|| {
        if *runtime == (Runtime::WhisperCpp { cpu_only: true }) {
            "cpu"
        } else {
            "unknown"
        }
    })
}

fn initialized_ggml_backend(log: &str) -> Option<&'static str> {
    let mut backend = None;
    // The VAD model initializes its own backend. Its CPU placement says nothing
    // about the encoder and decoder that were loaded earlier by the ASR model.
    for line in log
        .lines()
        .map(str::trim_start)
        .take_while(|line| !line.starts_with("whisper_vad_init_"))
    {
        if line
            .strip_prefix("whisper_init_with_params_no_state: use gpu")
            .and_then(|value| value.split_once('='))
            .is_some_and(|(_, value)| value.trim() == "0")
        {
            backend = Some("cpu");
        }
        let Some(info) = line.strip_prefix("whisper_backend_init_gpu: ") else {
            continue;
        };
        if info == "no GPU found" || info.starts_with("failed to initialize ") {
            backend = Some("cpu");
        } else if let Some(device) = info
            .strip_prefix("using ")
            .and_then(|value| value.strip_suffix(" backend"))
        {
            let name = device.to_ascii_lowercase();
            backend = if name
                .strip_prefix("mtl")
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
            {
                Some("metal")
            } else if name.starts_with("htp0") || name.starts_with("hexagon") {
                Some("hexagon")
            } else {
                ["vulkan", "cuda", "rocm", "metal", "opencl", "sycl", "cpu"]
                    .into_iter()
                    .find(|candidate| name.starts_with(candidate))
            };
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
            Self::FastFlowLmWhisper { .. } => "FastFlowLM Whisper (AMD XDNA2 NPU)",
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

fn whisper_cpu_threads() -> usize {
    // CPU fallback shares cores with the capture pipeline and foreground apps.
    let available = thread::available_parallelism().map_or(1, usize::from);
    (available / 2).clamp(1, 4)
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
        Runtime::WhisperCpp { .. } | Runtime::WhisperCppCoreMl => {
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
            if matches!(config.runtime, Runtime::WhisperCpp { cpu_only: true }) {
                command
                    .args(["-ng", "-t"])
                    .arg(whisper_cpu_threads().to_string());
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
            command.args(["--language", config.language.as_deref().unwrap_or("auto")]);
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
        Runtime::FastFlowLmWhisper { .. } => {
            unreachable!("FastFlowLM uses its private server session")
        }
    }
}

#[cfg(test)]
mod accelerator_tests {
    use super::*;

    #[test]
    fn coreml_sidecars_normalize_quantized_model_names() {
        let directory = tempfile::tempdir().unwrap();
        let weights = directory.path().join("ggml-base-q8_0.bin");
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
    }

    #[test]
    fn hexagon_requires_an_initialized_backend() {
        let runtime = Runtime::WhisperCpp { cpu_only: false };
        assert_eq!(
            observed_backend(&runtime, "whisper_backend_init_gpu: using HTP0 backend"),
            "hexagon"
        );
        assert_eq!(
            observed_backend(&runtime, "ggml-hex: Hexagon backend (experimental)"),
            "unknown"
        );
    }

    #[test]
    fn adreno_requires_an_initialized_opencl_backend() {
        let runtime = Runtime::WhisperCpp { cpu_only: false };
        assert_eq!(
            observed_backend(&runtime, "whisper_backend_init_gpu: using OpenCL backend"),
            "opencl"
        );
        assert_eq!(
            observed_backend(
                &runtime,
                "whisper_backend_init_gpu: using OpenCL backend\nwhisper_backend_init_gpu: failed to initialize OpenCL"
            ),
            "cpu"
        );
    }

    #[test]
    fn observed_backend_recognizes_confirmed_whisper_metal_device() {
        let runtime = Runtime::WhisperCpp { cpu_only: false };
        assert_eq!(
            observed_backend(&runtime, "whisper_backend_init_gpu: using MTL0 backend"),
            "metal"
        );
        assert_eq!(
            observed_backend(
                &runtime,
                "whisper_backend_init_gpu: found GPU device 0: MTL0"
            ),
            "unknown"
        );
        assert_eq!(
            observed_backend(
                &runtime,
                "whisper_backend_init_gpu: using MTL0 backend\nwhisper_backend_init_gpu: failed to initialize MTL0"
            ),
            "cpu"
        );
    }

    #[test]
    fn cpu_voice_activity_detection_does_not_override_asr_offload() {
        let log = "whisper_init_with_params_no_state: use gpu    = 1\n\
            whisper_backend_init_gpu: using MTL0 backend\n\
            whisper_vad_init_from_file_with_params: loading VAD model\n\
            whisper_backend_init_gpu: no GPU found";
        assert_eq!(
            observed_backend(&Runtime::WhisperCpp { cpu_only: false }, log),
            "metal"
        );
    }

    #[test]
    fn core_ml_encoder_and_initialized_ggml_backend_are_independent() {
        let runtime = Runtime::WhisperCppCoreMl;
        let metal = "whisper_init_state: Core ML model loaded\nwhisper_backend_init_gpu: using MTL0 backend";
        assert_eq!(observed_backend(&runtime, metal), "coreml");
        assert_eq!(initialized_ggml_backend(metal), Some("metal"));
        let cpu = "whisper_init_with_params_no_state: use gpu    = 0\nwhisper_init_state: Core ML model loaded";
        assert_eq!(observed_backend(&runtime, cpu), "coreml");
        assert_eq!(initialized_ggml_backend(cpu), Some("cpu"));
        assert_eq!(
            initialized_ggml_backend("whisper_init_state: Core ML model loaded"),
            None
        );
    }

    #[test]
    fn aneforge_reports_the_encoder_whisper_uses_when_core_ml_also_loads() {
        let runtime = Runtime::WhisperCppCoreMl;
        let log = "whisper_init_state: Core ML model loaded\nwhisper_init_state: ANEForge encoder loaded\nwhisper_backend_init_gpu: using MTL0 backend";
        assert_eq!(observed_backend(&runtime, log), "npu");
        assert_eq!(initialized_ggml_backend(log), Some("metal"));
    }
}
