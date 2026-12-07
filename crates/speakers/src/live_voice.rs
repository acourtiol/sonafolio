//! Long-lived, in-memory-only CAM++ inference for optional live voice hints.
//!
//! The helper protocol is private pipes: a one-time ready header (`u32::MAX`), then
//! each request is a little-endian `u32` sample count followed by normalized mono f32 samples at
//! 16 kHz. Each response is a little-endian dimension followed by finite little-endian f32 values.

use super::{Backend, Runtime, check_helper, stop_helper};
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

const READY_MAGIC: u32 = u32::MAX;
const MIN_SAMPLES: usize = 24_000;
const MAX_SAMPLES: usize = 160_000;
const MAX_DIMENSION: usize = 4096;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

struct Request {
    samples: Vec<f32>,
    response: SyncSender<io::Result<Vec<f32>>>,
}

/// Session-local identities for unknown voices. The oldest examples are retained
/// so a speaker who returns after a pause keeps the same number.
#[derive(Default)]
pub struct OnlineSpeakers {
    exemplars: Vec<Vec<f32>>,
}

impl OnlineSpeakers {
    pub fn classify(&mut self, voice: Vec<f32>) -> Option<u32> {
        let mut scores = self
            .exemplars
            .iter()
            .enumerate()
            .map(|(index, example)| (index, crate::profiles::cosine(example, &voice)))
            .collect::<Vec<_>>();
        scores.sort_by(|left, right| right.1.total_cmp(&left.1));
        if let Some(&(index, score)) = scores.first()
            && score >= 0.65
        {
            if scores.get(1).is_some_and(|(_, next)| score - next < 0.08) {
                return None;
            }
            return Some(index as u32 + 1);
        }
        if self.exemplars.len() >= 32 {
            return None;
        }
        self.exemplars.push(voice);
        Some(self.exemplars.len() as u32)
    }
}

/// A persistent isolated CAM++ process for short live voice samples. Audio and vectors travel
/// only through memory and private pipes; this type never writes them to disk.
pub struct LiveVoiceStream {
    helper: PathBuf,
    runtime: PathBuf,
    backend: Backend,
    child: Option<Child>,
    requests: Option<Sender<Request>>,
    cancelled: Arc<AtomicBool>,
}

impl LiveVoiceStream {
    pub(super) fn start_with_backend(
        helper: &Path,
        runtime: &Path,
        cancelled: Arc<AtomicBool>,
        backend: Backend,
    ) -> io::Result<Self> {
        check_helper(helper)?;
        Runtime::from_directory(runtime)?;
        check_cancelled(&cancelled)?;

        let mut command = Command::new(helper);
        backend.apply(&mut command);
        command
            .arg("--live-voice-stream")
            .arg(runtime)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = command.spawn()?;
        let Some(input) = child.stdin.take() else {
            stop_helper(&mut child);
            return Err(invalid(
                "The live voice helper did not open its input pipe.",
            ));
        };
        let Some(output) = child.stdout.take() else {
            stop_helper(&mut child);
            return Err(invalid(
                "The live voice helper did not open its output pipe.",
            ));
        };
        let (request_tx, request_rx) = mpsc::channel::<Request>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<io::Result<()>>(1);
        let worker = thread::Builder::new()
            .name("sonafolio-live-voice-pipe".to_owned())
            .spawn(move || pipe_worker(input, output, request_rx, ready_tx));
        if let Err(error) = worker {
            stop_helper(&mut child);
            return Err(error);
        }

        let started = Instant::now();
        loop {
            if let Err(error) = check_cancelled(&cancelled) {
                stop_helper(&mut child);
                drop(request_tx);
                return Err(error);
            }
            if started.elapsed() >= STARTUP_TIMEOUT {
                stop_helper(&mut child);
                drop(request_tx);
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The live voice helper did not become ready in time.",
                ));
            }
            match ready_rx.recv_timeout(POLL_INTERVAL) {
                Ok(Ok(())) => break,
                Ok(Err(error)) => {
                    stop_helper(&mut child);
                    drop(request_tx);
                    return Err(error);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    stop_helper(&mut child);
                    drop(request_tx);
                    return Err(io::Error::other(
                        "The live voice helper stopped during startup.",
                    ));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }

        Ok(Self {
            helper: helper.to_owned(),
            runtime: runtime.to_owned(),
            backend,
            child: Some(child),
            requests: Some(request_tx),
            cancelled,
        })
    }

    /// Embed 1.5 to 10 seconds of mono, normalized 16 kHz f32 PCM. Input and output remain in
    /// process memory; malformed, cancelled, or overlong operations terminate the helper.
    pub fn embed(&mut self, pcm_16khz: &[f32]) -> io::Result<Vec<f32>> {
        if !(MIN_SAMPLES..=MAX_SAMPLES).contains(&pcm_16khz.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "A live voice sample must contain 1.5 to 10 seconds of audio.",
            ));
        }
        if pcm_16khz
            .iter()
            .any(|sample| !sample.is_finite() || sample.abs() > 1.0)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "A live voice sample must contain finite normalized audio.",
            ));
        }
        let result = self.embed_once(pcm_16khz);
        if result.is_err()
            && self.backend != Backend::Cpu
            && !self.cancelled.load(Ordering::Acquire)
        {
            self.abort();
            *self = Self::start_with_backend(
                &self.helper,
                &self.runtime,
                self.cancelled.clone(),
                Backend::Cpu,
            )?;
            return self.embed_once(pcm_16khz);
        }
        result
    }

    fn embed_once(&mut self, pcm_16khz: &[f32]) -> io::Result<Vec<f32>> {
        if let Err(error) = check_cancelled(&self.cancelled) {
            self.abort();
            return Err(error);
        }
        let requests = self.requests.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                "The live voice stream is closed.",
            )
        })?;
        let (response_tx, response_rx) = mpsc::sync_channel(1);
        requests
            .send(Request {
                samples: pcm_16khz.to_vec(),
                response: response_tx,
            })
            .map_err(|_| {
                io::Error::new(io::ErrorKind::BrokenPipe, "The live voice helper stopped.")
            })?;

        let started = Instant::now();
        loop {
            if let Err(error) = check_cancelled(&self.cancelled) {
                self.abort();
                return Err(error);
            }
            if started.elapsed() >= REQUEST_TIMEOUT {
                self.abort();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The live voice helper timed out.",
                ));
            }
            match response_rx.recv_timeout(POLL_INTERVAL) {
                Ok(Ok(vector)) => return Ok(vector),
                Ok(Err(error)) => {
                    self.abort();
                    return Err(error);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.abort();
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "The live voice helper stopped during embedding.",
                    ));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn abort(&mut self) {
        self.requests.take();
        if let Some(mut child) = self.child.take() {
            stop_helper(&mut child);
        }
    }
}

impl Drop for LiveVoiceStream {
    fn drop(&mut self) {
        // The pipe worker is intentionally detached. Killing the direct helper closes the pipes,
        // releasing a blocked read/write without a potentially unbounded thread join.
        self.abort();
    }
}

fn pipe_worker(
    mut input: impl Write,
    mut output: impl Read,
    requests: Receiver<Request>,
    ready: SyncSender<io::Result<()>>,
) {
    if let Err(error) = read_ready(&mut output) {
        let _ = ready.send(Err(error));
        return;
    }
    if ready.send(Ok(())).is_err() {
        return;
    }

    let mut dimension = None;
    while let Ok(request) = requests.recv() {
        let response = write_request(&mut input, &request.samples)
            .and_then(|()| read_embedding(&mut output, dimension));
        match response {
            Ok((vector, actual_dimension)) => {
                dimension = Some(actual_dimension);
                let _ = request.response.send(Ok(vector));
            }
            Err(error) => {
                let _ = request.response.send(Err(error));
                return;
            }
        }
    }
}

fn read_ready(input: &mut impl Read) -> io::Result<()> {
    let mut header = [0; 4];
    input.read_exact(&mut header)?;
    if u32::from_le_bytes(header) != READY_MAGIC {
        return Err(invalid(
            "The live voice helper sent an invalid startup header.",
        ));
    }
    Ok(())
}

fn write_request(output: &mut impl Write, samples: &[f32]) -> io::Result<()> {
    let count = u32::try_from(samples.len()).map_err(io::Error::other)?;
    output.write_all(&count.to_le_bytes())?;
    for sample in samples {
        output.write_all(&sample.to_le_bytes())?;
    }
    output.flush()
}

fn read_embedding(
    input: &mut impl Read,
    expected_dimension: Option<usize>,
) -> io::Result<(Vec<f32>, usize)> {
    let mut header = [0; 4];
    input.read_exact(&mut header)?;
    let dimension = u32::from_le_bytes(header) as usize;
    if expected_dimension.is_some_and(|expected| dimension != expected)
        || !(1..=MAX_DIMENSION).contains(&dimension)
    {
        return Err(invalid(
            "The live voice helper returned an invalid embedding size.",
        ));
    }
    let mut vector = Vec::with_capacity(dimension);
    let mut value = [0; 4];
    for _ in 0..dimension {
        input.read_exact(&mut value)?;
        vector.push(f32::from_le_bytes(value));
    }
    if vector.iter().any(|value| !value.is_finite()) || vector.iter().all(|value| *value == 0.0) {
        return Err(invalid(
            "The live voice helper returned an invalid embedding.",
        ));
    }
    Ok((vector, dimension))
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Live voice recognition was cancelled.",
        ))
    } else {
        Ok(())
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::LocalSpeakers;
    use std::{fs, os::unix::fs::PermissionsExt, sync::atomic::AtomicBool};

    fn fake_speakers(script_body: &str) -> (tempfile::TempDir, LocalSpeakers) {
        let temp = tempfile::tempdir().unwrap();
        let helper = temp.path().join("fake-helper.sh");
        fs::write(&helper, format!("#!/bin/sh\n{script_body}\n")).unwrap();
        let mut permissions = fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&helper, permissions).unwrap();
        let runtime = temp.path().join("runtime");
        fs::create_dir_all(runtime.join("lib")).unwrap();
        fs::create_dir_all(runtime.join("models/sherpa-onnx-pyannote-segmentation-3-0")).unwrap();
        fs::write(Runtime::native_library(&runtime), b"fake").unwrap();
        fs::write(
            runtime.join("models/sherpa-onnx-pyannote-segmentation-3-0/model.onnx"),
            b"fake",
        )
        .unwrap();
        fs::write(
            runtime.join("models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx"),
            b"fake",
        )
        .unwrap();
        let speakers = LocalSpeakers::new(helper, runtime).unwrap();
        (temp, speakers)
    }

    #[test]
    fn helper_protocol_returns_bounded_finite_vector_over_pipes() {
        let (_temp, speakers) = fake_speakers(
            "printf '\\377\\377\\377\\377'\nprintf '\\002\\000\\000\\000\\000\\000\\000\\077\\000\\000\\200\\276'\ncat >/dev/null",
        );
        let mut stream = speakers
            .live_voice_stream(Arc::new(AtomicBool::new(false)))
            .unwrap();
        assert_eq!(stream.embed(&[0.0; MIN_SAMPLES]).unwrap(), vec![0.5, -0.25]);
        assert!(stream.embed(&[0.0; MIN_SAMPLES - 1]).is_err());
    }

    #[test]
    fn cancellation_kills_a_helper_blocked_on_a_pipe_without_joining_its_reader() {
        let (_temp, speakers) = fake_speakers("printf '\\377\\377\\377\\377'\ncat >/dev/null");
        let cancelled = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&cancelled);
        let mut stream = speakers.live_voice_stream(cancelled).unwrap();
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(75));
            signal.store(true, Ordering::Release);
        });
        let error = stream.embed(&[0.0; MIN_SAMPLES]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        cancel_thread.join().unwrap();
    }

    #[test]
    fn malformed_embedding_dimension_is_rejected_and_closes_the_stream() {
        let (_temp, speakers) = fake_speakers(
            "printf '\\377\\377\\377\\377'\nprintf '\\001\\020\\000\\000'\ncat >/dev/null",
        );
        let mut stream = speakers
            .live_voice_stream(Arc::new(AtomicBool::new(false)))
            .unwrap();
        let error = stream.embed(&[0.0; MIN_SAMPLES]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(stream.requests.is_none());
    }
}

#[cfg(test)]
mod online_tests {
    use super::*;

    #[test]
    fn recurring_unknown_voices_keep_session_numbers_and_ambiguous_audio_is_unlabeled() {
        let mut speakers = OnlineSpeakers::default();
        assert_eq!(speakers.classify(vec![1., 0.]), Some(1));
        assert_eq!(speakers.classify(vec![0., 1.]), Some(2));
        assert_eq!(speakers.classify(vec![0.9, 0.1]), Some(1));
        assert_eq!(speakers.classify(vec![1., 1.]), None);
    }
}
