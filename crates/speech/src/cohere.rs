//! Private, bounded protocol for the packaged transcribe.cpp child.
use crate::{Configuration, Runtime};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_REPLY: u64 = 32 * 1024 * 1024;
const MAX_HEADER: u64 = 64 * 1024;
const MAX_LIVE: usize = 4 * 1024 * 1024;
const RATE: u32 = 16_000;
pub const HELPER: &str = "--cohere-worker-v1";

pub fn supports_language(code: &str) -> bool {
    matches!(
        code,
        "ar" | "zh"
            | "nl"
            | "en"
            | "fr"
            | "de"
            | "el"
            | "it"
            | "ja"
            | "ko"
            | "pl"
            | "pt"
            | "es"
            | "vi"
    )
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Word {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
}
#[derive(Debug, Serialize, Deserialize, Default)]
pub struct Output {
    pub text: String,
    pub words: Vec<Word>,
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Ready(String),
    Result(Output),
    Error { stage: String, message: String },
}
#[derive(Serialize, Deserialize)]
enum Request {
    File(PathBuf),
    Wav(usize),
}
enum Job {
    File(PathBuf),
    Wav(Arc<[u8]>),
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn frame(reader: &mut impl BufRead, limit: u64) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader.take(limit + 1).read_until(b'\n', &mut buf)?;
    if buf.is_empty() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if buf.len() as u64 > limit || buf.last() != Some(&b'\n') {
        return Err(invalid("Invalid Cohere frame"));
    }
    Ok(buf)
}

fn send(w: &mut impl Write, value: &impl Serialize, limit: u64) -> io::Result<()> {
    let data = serde_json::to_vec(value)?;
    if data.len() as u64 >= limit {
        return Err(invalid("Cohere output limit exceeded"));
    }
    w.write_all(&data)?;
    w.write_all(b"\n")?;
    w.flush()
}

fn samples(r: impl Read, recover_quiet: bool) -> io::Result<Vec<f32>> {
    let mut wav = hound::WavReader::new(r).map_err(|_| invalid("Invalid WAV"))?;
    let spec = wav.spec();
    if spec.channels != 1
        || spec.sample_rate != RATE
        || spec.bits_per_sample != 16
        || spec.sample_format != hound::SampleFormat::Int
        || wav.duration() > RATE * 60 * 60 * 8
    {
        return Err(invalid(
            "Expected at most eight hours of mono 16 kHz PCM16 audio",
        ));
    }
    let mut data = Vec::new();
    // Live windows have already passed the source-specific caption detector.
    // For retained files use a new detector for each track, before conversion.
    let mut detector = crate::quiet::FileRecovery::default();
    let mut frame = [0i16; crate::quiet::FRAME_SAMPLES];
    let mut reader = wav.samples::<i16>();
    loop {
        let n = reader.len().min(frame.len());
        if n == 0 {
            break;
        }
        for sample in &mut frame[..n] {
            *sample = reader
                .next()
                .and_then(Result::ok)
                .ok_or_else(|| invalid("Truncated WAV"))?;
        }
        if recover_quiet {
            detector.observe(&frame[..n], &mut data);
        }
        data.extend(frame[..n].iter().map(|&s| f32::from(s) / 32768.0));
    }
    detector.finish(&mut data);
    if data.is_empty() {
        return Err(invalid("Empty WAV"));
    }
    Ok(data)
}

fn validate(out: &Output, duration: u64) -> io::Result<()> {
    if out.text.trim().is_empty() != out.words.is_empty() {
        return Err(invalid("Missing Cohere word timestamps"));
    }
    let mut end = 0;
    for word in &out.words {
        if word.text.trim().is_empty()
            || word.start_ms < end
            || word.start_ms >= word.end_ms
            || word.end_ms > duration
        {
            return Err(invalid("Invalid Cohere word timing"));
        }
        end = word.end_ms;
    }
    Ok(())
}

// Both models can invent sentences from one click surrounded by digital silence.
// Require 16 sample changes at any amplitude. A constant DC offset is also silent.
// Never trim audio or change the timestamps of a quiet reply.
fn decodable(pcm: &[f32]) -> bool {
    pcm.len() >= 320
        && pcm
            .windows(2)
            .filter(|pair| pair[0] != pair[1])
            .nth(15)
            .is_some()
}

pub fn worker() -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    let mut stage = "load";
    let result = (|| -> io::Result<()> {
        let args = std::env::args_os().skip(2).collect::<Vec<_>>();
        let [library, model, device, language, variant] = args.as_slice() else {
            return Err(invalid("Invalid Cohere launch"));
        };
        let language = language
            .to_str()
            .filter(|l| supports_language(l))
            .ok_or_else(|| invalid("Unsupported meeting language"))?;
        let nano = match variant.to_str() {
            Some("nano") => true,
            Some("standard") => false,
            _ => return Err(invalid("Invalid Cohere model")),
        };
        let device = device
            .to_str()
            .filter(|d| supported_requested_device(d))
            .ok_or_else(|| invalid("Unsupported device"))?;
        crate::cohere_install::verify(library.as_ref(), model.as_ref(), nano)?;
        let mut engine = crate::cohere_native::load(library.as_ref(), model.as_ref(), device)?;
        send(
            &mut stdout,
            &Reply::Ready(engine.device().to_owned()),
            MAX_REPLY,
        )?;
        stage = "decode";
        let mut input = io::stdin().lock();
        while !input.fill_buf()?.is_empty() {
            let request: Request = serde_json::from_slice(&frame(&mut input, MAX_HEADER)?)?;
            let pcm = match request {
                Request::File(path) if path.is_absolute() && path.is_file() => {
                    samples(BufReader::new(std::fs::File::open(path)?), true)?
                }
                Request::Wav(len) if len <= MAX_LIVE => {
                    let mut buf = vec![0; len];
                    input.read_exact(&mut buf)?;
                    samples(&buf[..], false)?
                }
                _ => return Err(invalid("Invalid Cohere input")),
            };
            let output = if decodable(&pcm) {
                engine.run(&pcm, language)?
            } else {
                Output::default()
            };
            validate(&output, (pcm.len() as u64).div_ceil(16))?;
            send(&mut stdout, &Reply::Result(output), MAX_REPLY)?;
        }
        Ok(())
    })();
    if let Err(e) = &result {
        let _ = send(
            &mut stdout,
            &Reply::Error {
                stage: stage.into(),
                message: e.to_string().chars().take(512).collect(),
            },
            MAX_REPLY,
        );
    }
    result
}

pub struct Session {
    child: Child,
    tx: Option<mpsc::SyncSender<Job>>,
    rx: mpsc::Receiver<io::Result<Reply>>,
    timeout: Duration,
    device: String,
}

impl Session {
    pub fn start(config: &Configuration, cancelled: &AtomicBool) -> io::Result<Self> {
        let Runtime::Cohere {
            library,
            device,
            nano,
            ..
        } = &config.runtime
        else {
            return Err(invalid("Expected Cohere configuration"));
        };
        let language = config
            .language
            .as_deref()
            .filter(|l| supports_language(l))
            .ok_or_else(|| invalid("Choose a supported language for Cohere"))?;
        if cancelled.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if !config.executable.is_absolute()
            || !config.model.is_absolute()
            || !library.is_absolute()
            || config.timeout.is_zero()
        {
            return Err(invalid("Invalid Cohere configuration"));
        }
        let mut command = Command::new(&config.executable);
        command
            .arg(HELPER)
            .arg(library)
            .arg(&config.model)
            .arg(device)
            .arg(language)
            .arg(if *nano { "nano" } else { "standard" })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let (jobs, requests) = mpsc::sync_channel(1);
        let (responses, rx) = mpsc::sync_channel(1);
        let mut session = Self {
            child: command.spawn()?,
            tx: Some(jobs),
            rx,
            timeout: config.timeout,
            device: String::new(),
        };
        let mut input = session
            .child
            .stdin
            .take()
            .ok_or_else(|| invalid("Missing Cohere input pipe"))?;
        let mut output = BufReader::new(
            session
                .child
                .stdout
                .take()
                .ok_or_else(|| invalid("Missing Cohere output pipe"))?,
        );
        thread::Builder::new()
            .name("cohere-pipe".into())
            .spawn(move || {
                let read = |output: &mut BufReader<_>| -> io::Result<Reply> {
                    Ok(serde_json::from_slice(&frame(output, MAX_REPLY)?)?)
                };
                if responses.send(read(&mut output)).is_err() {
                    return;
                }
                for job in requests {
                    let result = (|| {
                        match job {
                            Job::File(path) => send(&mut input, &Request::File(path), MAX_HEADER)?,
                            Job::Wav(wav) => {
                                send(&mut input, &Request::Wav(wav.len()), MAX_HEADER)?;
                                input.write_all(&wav)?;
                                input.flush()?;
                            }
                        }
                        read(&mut output)
                    })();
                    let failed = result.is_err();
                    if responses.send(result).is_err() || failed {
                        break;
                    }
                }
            })?;
        match session.wait(cancelled, config.timeout.min(Duration::from_secs(120)))? {
            Reply::Ready(actual)
                if reported_device_backend(&actual)
                    .is_some_and(|backend| device == "auto" || backend == device) =>
            {
                session.device = actual;
            }
            _ => return Err(invalid("Invalid Cohere startup response")),
        }
        Ok(session)
    }
    pub fn device(&self) -> &str {
        &self.device
    }
    fn wait(&mut self, cancelled: &AtomicBool, timeout: Duration) -> io::Result<Reply> {
        let started = Instant::now();
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if started.elapsed() >= timeout {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match self.rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Ok(Reply::Error { stage, message })) => {
                    return Err(io::Error::other(format!("Cohere {stage}: {message}")));
                }
                Ok(reply) => return reply,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
    fn decode(&mut self, job: Job, cancelled: &AtomicBool) -> io::Result<Output> {
        let result = (|| {
            self.tx
                .as_ref()
                .ok_or(io::ErrorKind::BrokenPipe)?
                .try_send(job)
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
            match self.wait(cancelled, self.timeout)? {
                Reply::Result(result) => Ok(result),
                _ => Err(invalid("Unexpected Cohere response")),
            }
        })();
        if result.is_err() {
            self.stop();
        }
        result
    }
    pub fn transcribe(
        &mut self,
        path: &Path,
        cancelled: &AtomicBool,
        progress: &mut dyn FnMut(u8),
    ) -> io::Result<Output> {
        progress(0);
        let output = self.decode(Job::File(path.canonicalize()?), cancelled)?;
        progress(100);
        Ok(output)
    }
    pub(crate) fn live(&mut self, wav: Arc<[u8]>, cancelled: &AtomicBool) -> io::Result<Output> {
        if wav.len() > MAX_LIVE {
            return Err(invalid("Cohere live window too large"));
        }
        self.decode(Job::Wav(wav), cancelled)
    }
    fn stop(&mut self) {
        self.tx.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn supported_requested_device(device: &str) -> bool {
    matches!(device, "auto" | "metal" | "cpu" | "vulkan")
}

fn reported_device_backend(device: &str) -> Option<&str> {
    match device.split_once(':') {
        Some((backend, name)) => {
            (supported_requested_device(backend) && backend != "auto" && !name.trim().is_empty())
                .then_some(backend)
        }
        None => (supported_requested_device(device) && device != "auto").then_some(device),
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.tx.take();
        for _ in 0..10 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.stop();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retained_audio_recovers_quiet_speech_once_without_moving_or_overwriting_samples() {
        let n = crate::quiet::FRAME_SAMPLES;
        let mut pcm = vec![0i16; 5 * n];
        for i in 0..3 * n {
            let amp = if i % n < n / 2 { 95 } else { 40 };
            pcm.push(if i % 80 < 40 { amp } else { -amp });
        }
        pcm.extend([0; crate::quiet::FRAME_SAMPLES]);
        pcm.extend([1200; 1777]);
        let mut bytes = io::Cursor::new(Vec::new());
        let mut wav = hound::WavWriter::new(
            &mut bytes,
            hound::WavSpec {
                channels: 1,
                sample_rate: RATE,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for &s in &pcm {
            wav.write_sample(s).unwrap();
        }
        wav.finalize().unwrap();
        let data = bytes.into_inner();
        let live = samples(&data[..], false).unwrap();
        let retained = samples(&data[..], true).unwrap();
        assert_eq!(live.len(), pcm.len());
        assert_eq!(retained.len(), pcm.len());
        assert!(
            live.iter()
                .zip(pcm)
                .all(|(&x, y)| x * 32768.0 == f32::from(y))
        );
        assert_eq!(live[..5 * n], retained[..5 * n]);
        assert_eq!(live[8 * n..], retained[8 * n..]);
        assert!(
            retained[5 * n..8 * n]
                .iter()
                .any(|x| x.abs() * 32768.0 > 250.0)
        );
    }

    #[test]
    fn isolated_clicks_are_skipped_but_very_quiet_replies_are_kept() {
        let mut pcm = vec![0.; 8 * 16_000];
        assert!(!decodable(&pcm));
        pcm[64_000] = 1. / 32768.;
        assert!(!decodable(&pcm));
        pcm[64_000] = -1.;
        assert!(!decodable(&pcm));
        pcm.fill(1. / 32768.);
        assert!(!decodable(&pcm));
        for sample in pcm[64_000..64_014].iter_mut().step_by(2) {
            *sample = -1. / 32768.;
        }
        assert!(!decodable(&pcm));
        pcm[64_014] = -1. / 32768.;
        assert!(decodable(&pcm));
        assert!(!decodable(&pcm[63_990..64_309]));
        assert!(decodable(&pcm[63_990..64_310]));
    }

    #[test]
    fn accepted_languages_are_explicit() {
        for language in "ar zh nl en fr de el it ja ko pl pt es vi".split_whitespace() {
            assert!(supports_language(language))
        }
        for language in ["", "auto", "mixed", "ru", "fr-FR"] {
            assert!(!supports_language(language))
        }
    }

    #[test]
    fn automatic_device_handshake_accepts_only_known_devices_with_names() {
        assert!(supported_requested_device("auto"));
        assert_eq!(reported_device_backend("vulkan:GPU0"), Some("vulkan"));
        assert_eq!(reported_device_backend("cpu:CPU"), Some("cpu"));
        assert_eq!(reported_device_backend("vulkan"), Some("vulkan"));
        assert_eq!(reported_device_backend("vulkan:"), None);
        assert_eq!(reported_device_backend("unknown-backend:GPU"), None);
        assert_eq!(reported_device_backend("unknown"), None);
    }
    #[test]
    fn invalid_frames_and_word_times_are_rejected() {
        assert!(frame(&mut &b"1234\n"[..], 4).is_err());
        assert!(frame(&mut &b"123"[..], 4).is_err());
        let mut out = Output {
            text: "Merci".into(),
            words: vec![Word {
                text: "Merci".into(),
                start_ms: 2,
                end_ms: 5,
            }],
        };
        assert!(validate(&out, 4).is_err());
        assert!(validate(&out, 5).is_ok());
        out.words[0].start_ms = 5;
        assert!(validate(&out, 6).is_err());
    }

    #[cfg(unix)]
    fn helper(script: &str, timeout: Duration) -> (tempfile::TempDir, Configuration) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("worker");
        std::fs::write(&executable, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut config = Configuration {
            executable,
            model: dir.path().join("model"),
            language: Some("fr".into()),
            prompt: None,
            runtime: Runtime::WhisperCpp { cpu_only: true },
            fallbacks: vec![],
            timeout,
        };
        config.runtime = Runtime::Cohere {
            library: dir.path().join("lib"),
            nano: true,
            device: "metal".into(),
            fallback: Box::new(config.clone()),
        };
        (dir, config)
    }

    #[cfg(unix)]
    #[test]
    fn rejects_crash_wrong_device_bad_launch_and_stalled_load() {
        for (script, kind) in [
            ("exit 7", io::ErrorKind::UnexpectedEof),
            (r#"echo '{"Ready":"cpu:CPU"}'"#, io::ErrorKind::InvalidData),
            (
                r#"echo '{"Error":{"stage":"load","message":"missing model"}}'"#,
                io::ErrorKind::Other,
            ),
            ("exec sleep 30", io::ErrorKind::TimedOut),
        ] {
            let (_dir, config) = helper(script, Duration::from_millis(500));
            let error = Session::start(&config, &AtomicBool::new(false))
                .err()
                .unwrap();
            assert_eq!(error.kind(), kind);
        }
    }

    #[cfg(unix)]
    #[test]
    fn automatic_device_reports_the_backend_selected_by_the_worker() {
        let (_dir, mut config) = helper(
            r#"echo '{"Ready":"vulkan:GPU0"}'
exec sleep 30"#,
            Duration::from_secs(10),
        );
        let Runtime::Cohere { device, .. } = &mut config.runtime else {
            unreachable!();
        };
        *device = "auto".into();

        let session = Session::start(&config, &AtomicBool::new(false)).unwrap();

        assert_eq!(session.device(), "vulkan:GPU0");
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_interrupts_blocked_pipe_and_reaps_worker() {
        let (_dir, config) = helper(
            r#"echo '{"Ready":"metal:MTL0"}'
exec sleep 30"#,
            Duration::from_secs(10),
        );
        let cancelled = AtomicBool::new(false);
        let mut session = Session::start(&config, &cancelled).unwrap();
        thread::scope(|s| {
            s.spawn(|| {
                thread::sleep(Duration::from_millis(60));
                cancelled.store(true, Ordering::Release);
            });
            let err = session
                .live(vec![1; MAX_LIVE].into(), &cancelled)
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Interrupted);
            assert!(session.child.try_wait().unwrap().is_some());
        });
    }
}
