use crate::PARAKEET_MODEL_ID;
use std::{
    io::{self, Read, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

const MAX_SAMPLES: usize = 960_000;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(10);

struct WriteRequest {
    samples: Vec<i16>,
    completed: SyncSender<io::Result<()>>,
}

/// A persistent CPU Parakeet helper. Pipe workers isolate potentially blocking I/O
/// from the caller so cancellation and deadlines remain responsive.
pub(crate) struct ParakeetSession {
    child: Option<Child>,
    requests: Option<SyncSender<WriteRequest>>,
    responses: Option<Receiver<io::Result<Vec<u8>>>>,
}

impl ParakeetSession {
    pub(crate) fn sample_usage(&self, usage: &mut crate::calibration_usage::ProcessUsage) {
        if let Some(child) = &self.child {
            usage.sample(child);
        }
    }

    pub(crate) fn new(
        helper: &Path,
        runtime: &Path,
        model: &Path,
        time_left: Duration,
        cancelled: &AtomicBool,
    ) -> io::Result<Self> {
        check_cancelled(cancelled)?;
        let deadline = deadline_after(time_left);
        check_deadline(deadline)?;
        if !helper.is_absolute() || !runtime.is_absolute() || !model.is_absolute() {
            return Err(invalid("Parakeet helper and asset paths must be absolute."));
        }

        let mut command = Command::new(helper);
        command
            .arg("--parakeet-stream")
            .arg(runtime)
            .arg(model)
            .arg(cpu_threads().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }

        let mut child = command.spawn()?;
        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                stop_child(&mut child);
                return Err(io::Error::other(
                    "Parakeet helper stdout pipe is unavailable.",
                ));
            }
        };
        let stdin = match child.stdin.take() {
            Some(stdin) => stdin,
            None => {
                stop_child(&mut child);
                return Err(io::Error::other(
                    "Parakeet helper stdin pipe is unavailable.",
                ));
            }
        };

        let responses = match spawn_reader(stdout) {
            Ok(responses) => responses,
            Err(error) => {
                stop_child(&mut child);
                return Err(error);
            }
        };
        let requests = match spawn_writer(stdin) {
            Ok(requests) => requests,
            Err(error) => {
                stop_child(&mut child);
                drop(responses);
                return Err(error);
            }
        };

        let ready = match wait_for_frame(&mut child, &responses, deadline, cancelled) {
            Ok(ready) => ready,
            Err(error) => {
                stop_child(&mut child);
                drop(requests);
                drop(responses);
                return Err(error);
            }
        };
        if let Err(error) = parse_ready(&ready) {
            stop_child(&mut child);
            drop(requests);
            drop(responses);
            return Err(error);
        }

        Ok(Self {
            child: Some(child),
            requests: Some(requests),
            responses: Some(responses),
        })
    }

    pub(crate) fn decode(
        &mut self,
        pcm: &[i16],
        time_left: Duration,
        cancelled: &AtomicBool,
    ) -> io::Result<String> {
        check_cancelled(cancelled)?;
        let deadline = deadline_after(time_left);
        check_deadline(deadline)?;
        if pcm.is_empty() || pcm.len() > MAX_SAMPLES {
            return Err(invalid("Parakeet input must contain 1–960000 samples."));
        }

        let requests = self
            .requests
            .as_ref()
            .ok_or_else(|| invalid("Parakeet session is closed."))?;
        let responses = self
            .responses
            .as_ref()
            .ok_or_else(|| invalid("Parakeet session is closed."))?;
        let child = self
            .child
            .as_mut()
            .ok_or_else(|| invalid("Parakeet session is closed."))?;

        let (completed_tx, completed_rx) = mpsc::sync_channel(1);
        match requests.try_send(WriteRequest {
            samples: pcm.to_vec(),
            completed: completed_tx,
        }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                return self.poison(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Parakeet input writer is not keeping up.",
                ));
            }
            Err(TrySendError::Disconnected(_)) => {
                return self.poison(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "Parakeet input writer has stopped.",
                ));
            }
        }

        let mut write_result = None;
        let mut response = None;
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return self.poison(cancelled_error());
            }
            if Instant::now() >= deadline {
                return self.poison(timeout_error("Parakeet decode timed out."));
            }

            if write_result.is_none() {
                match completed_rx.try_recv() {
                    Ok(result) => write_result = Some(result),
                    Err(TryRecvError::Disconnected) => {
                        return self.poison(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "Parakeet input writer exited unexpectedly.",
                        ));
                    }
                    Err(TryRecvError::Empty) => {}
                }
            }
            if response.is_none() {
                match responses.try_recv() {
                    Ok(Ok(frame)) => response = Some(frame),
                    Ok(Err(error)) => return self.poison(error),
                    Err(TryRecvError::Disconnected) => {
                        return self.poison(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "Parakeet output reader exited unexpectedly.",
                        ));
                    }
                    Err(TryRecvError::Empty) => {}
                }
            }
            if matches!(write_result.as_ref(), Some(Err(_)))
                && let Some(Err(error)) = write_result.take()
            {
                return self.poison(error);
            }
            if matches!(write_result.as_ref(), Some(Ok(())))
                && let Some(frame) = response.take()
            {
                let parsed = parse_response(&frame);
                return match parsed {
                    Ok(text) => Ok(text),
                    Err(error) if error.kind() == io::ErrorKind::InvalidData => self.poison(error),
                    Err(error) => Err(error),
                };
            }

            match child.try_wait() {
                Ok(Some(_)) => {
                    return self.poison(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "Parakeet helper exited before completing the request.",
                    ));
                }
                Ok(None) => {}
                Err(error) => return self.poison(error),
            }
            thread::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }

    fn poison<T>(&mut self, error: io::Error) -> io::Result<T> {
        self.abort();
        Err(error)
    }

    fn abort(&mut self) {
        self.requests.take();
        self.responses.take();
        if let Some(mut child) = self.child.take() {
            stop_child(&mut child);
        }
    }
}

impl Drop for ParakeetSession {
    fn drop(&mut self) {
        self.abort();
    }
}

fn spawn_reader(
    mut stdout: impl Read + Send + 'static,
) -> io::Result<Receiver<io::Result<Vec<u8>>>> {
    let (sender, receiver) = mpsc::sync_channel(2);
    thread::Builder::new()
        .name("localscribe-parakeet-output".into())
        .spawn(move || {
            loop {
                let frame = read_frame(&mut stdout);
                let finished = frame.is_err();
                if sender.send(frame).is_err() || finished {
                    break;
                }
            }
        })?;
    Ok(receiver)
}

fn spawn_writer(mut stdin: ChildStdin) -> io::Result<SyncSender<WriteRequest>> {
    let (sender, receiver) = mpsc::sync_channel::<WriteRequest>(1);
    thread::Builder::new()
        .name("localscribe-parakeet-input".into())
        .spawn(move || {
            while let Ok(request) = receiver.recv() {
                let result = write_frame(&mut stdin, &request.samples);
                let failed = result.is_err();
                let _ = request.completed.send(result);
                if failed {
                    break;
                }
            }
        })?;
    Ok(sender)
}

fn write_frame(writer: &mut impl Write, samples: &[i16]) -> io::Result<()> {
    if samples.is_empty() || samples.len() > MAX_SAMPLES {
        return Err(invalid(
            "Parakeet input sample count is outside protocol limits.",
        ));
    }
    writer.write_all(&encode_samples(samples)?)?;
    writer.flush()
}

fn read_frame(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    reader.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > MAX_RESPONSE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Parakeet response frame length is invalid.",
        ));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn wait_for_frame(
    child: &mut Child,
    responses: &Receiver<io::Result<Vec<u8>>>,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> io::Result<Vec<u8>> {
    loop {
        check_cancelled(cancelled)?;
        if Instant::now() >= deadline {
            return Err(timeout_error("Parakeet helper startup timed out."));
        }
        match responses.try_recv() {
            Ok(result) => return result,
            Err(TryRecvError::Disconnected) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "Parakeet output reader exited during startup.",
                ));
            }
            Err(TryRecvError::Empty) => {}
        }
        if child.try_wait()?.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "Parakeet helper exited before reporting readiness.",
            ));
        }
        thread::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

fn parse_ready(bytes: &[u8]) -> io::Result<()> {
    let value = parse_json(bytes)?;
    if value.get("error").and_then(Value::as_str).is_some() {
        return Err(io::Error::other(response_error(&value)));
    }
    if value.get("ready").and_then(Value::as_bool) != Some(true)
        || value.get("backend").and_then(Value::as_str) != Some("cpu")
        || value.get("model").and_then(Value::as_str) != Some(PARAKEET_MODEL_ID)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Parakeet helper returned an incompatible readiness message.",
        ));
    }
    Ok(())
}

fn parse_response(bytes: &[u8]) -> io::Result<String> {
    let value = parse_json(bytes)?;
    if value.get("error").and_then(Value::as_str).is_some() {
        return Err(io::Error::other(response_error(&value)));
    }
    if value.get("backend").and_then(Value::as_str) != Some("cpu") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Parakeet helper returned an unexpected backend.",
        ));
    }
    value
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Parakeet helper response has no text field.",
            )
        })
}

fn parse_json(bytes: &[u8]) -> io::Result<Value> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Parakeet response exceeds the protocol size limit.",
        ));
    }
    serde_json::from_slice(bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Parakeet helper returned malformed JSON: {error}"),
        )
    })
}

fn response_error(value: &Value) -> String {
    let message = value
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("Parakeet helper reported an error.");
    format!("Parakeet helper: {message}")
}

fn encode_samples(samples: &[i16]) -> io::Result<Vec<u8>> {
    if samples.is_empty() || samples.len() > MAX_SAMPLES {
        return Err(invalid(
            "Parakeet input sample count is outside protocol limits.",
        ));
    }
    let count = u32::try_from(samples.len())
        .map_err(|_| invalid("Parakeet input sample count does not fit the protocol."))?;
    let mut bytes = Vec::with_capacity(4 + samples.len() * 4);
    bytes.extend_from_slice(&count.to_le_bytes());
    for sample in samples {
        let normalized = f32::from(*sample) / 32768.0;
        bytes.extend_from_slice(&normalized.to_le_bytes());
    }
    Ok(bytes)
}

fn cpu_threads() -> usize {
    thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .clamp(1, 16)
}

fn deadline_after(time_left: Duration) -> Instant {
    Instant::now()
        .checked_add(time_left)
        .unwrap_or_else(Instant::now)
}

fn check_deadline(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        Err(timeout_error("Parakeet operation timed out."))
    } else {
        Ok(())
    }
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(cancelled_error())
    } else {
        Ok(())
    }
}

fn cancelled_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Parakeet operation cancelled.")
}

fn timeout_error(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, message)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn stop_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_frame_is_sample_count_then_little_endian_normalized_f32_samples() {
        let frame = encode_samples(&[0x1234, -2]).unwrap();
        assert_eq!(&frame[..4], &[2, 0, 0, 0]);
        let first = f32::from_le_bytes(frame[4..8].try_into().unwrap());
        let second = f32::from_le_bytes(frame[8..12].try_into().unwrap());
        assert_eq!(first, 4660.0 / 32768.0);
        assert_eq!(second, -2.0 / 32768.0);
    }

    #[test]
    fn response_frames_enforce_length_and_complete_reads() {
        let mut framed = [5u8, 0, 0, 0, b'{', b'}', b' ', b' ', b' '].as_slice();
        assert_eq!(read_frame(&mut framed).unwrap(), b"{}   ");
        let mut truncated = [4u8, 0, 0, 0, b'{'].as_slice();
        assert_eq!(
            read_frame(&mut truncated).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let oversized_header = ((MAX_RESPONSE_BYTES as u32) + 1).to_le_bytes();
        let mut oversized = oversized_header.as_slice();
        assert_eq!(
            read_frame(&mut oversized).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn protocol_responses_require_expected_backend_and_model() {
        assert!(
            parse_ready(br#"{"ready":true,"backend":"cpu","model":"parakeet-tdt-0.6b-v3"}"#)
                .is_ok()
        );
        assert_eq!(
            parse_ready(br#"{"ready":true,"backend":"cuda","model":"parakeet-tdt-0.6b-v3"}"#)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            parse_response(br#"{"error":"model unavailable"}"#)
                .unwrap_err()
                .to_string(),
            "Parakeet helper: model unavailable"
        );
        assert_eq!(
            parse_response(br#"{"text":"hello","backend":"cpu"}"#).unwrap(),
            "hello"
        );
    }

    #[test]
    fn pcm_count_is_bounded_and_threads_are_capped() {
        assert_eq!(
            encode_samples(&[]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            encode_samples(&vec![0; MAX_SAMPLES + 1])
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert!((1..=16).contains(&cpu_threads()));
    }

    #[cfg(unix)]
    #[test]
    fn persistent_child_frames_multiple_pcm_requests() {
        use std::{os::unix::fs::PermissionsExt, sync::atomic::AtomicBool};

        let directory = tempfile::tempdir().unwrap();
        let helper = directory.path().join("fake-parakeet");
        std::fs::write(
            &helper,
            r##"#!/bin/sh
printf '\075\000\000\000{"ready":true,"backend":"cpu","model":"parakeet-tdt-0.6b-v3"}'
while :; do
  count=$(dd bs=1 count=4 2>/dev/null | od -An -tu4 -N4 | tr -d ' \n')
  [ -n "$count" ] || exit 0
  dd bs=4 count="$count" of=/dev/null 2>/dev/null || exit 1
  printf '\035\000\000\000{"text":"ok","backend":"cpu"}'
done
"##,
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&helper, permissions).unwrap();

        let cancelled = AtomicBool::new(false);
        let mut session = ParakeetSession::new(
            &helper,
            directory.path(),
            directory.path(),
            Duration::from_secs(3),
            &cancelled,
        )
        .unwrap();
        assert_eq!(
            session
                .decode(&[100, -100], Duration::from_secs(2), &cancelled)
                .unwrap(),
            "ok"
        );
        assert_eq!(
            session
                .decode(&[0], Duration::from_secs(2), &cancelled)
                .unwrap(),
            "ok"
        );
    }

    #[cfg(unix)]
    #[test]
    fn deadline_kills_helper_and_unblocks_a_pipe_write() {
        use std::{os::unix::fs::PermissionsExt, sync::atomic::AtomicBool};

        let directory = tempfile::tempdir().unwrap();
        let helper = directory.path().join("stuck-parakeet");
        std::fs::write(
            &helper,
            r##"#!/bin/sh
printf '\075\000\000\000{"ready":true,"backend":"cpu","model":"parakeet-tdt-0.6b-v3"}'
exec sleep 30
"##,
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&helper, permissions).unwrap();

        let cancelled = AtomicBool::new(false);
        let mut session = ParakeetSession::new(
            &helper,
            directory.path(),
            directory.path(),
            Duration::from_secs(2),
            &cancelled,
        )
        .unwrap();
        let started = Instant::now();
        // The helper never reads stdin. This payload exceeds an OS pipe buffer and
        // therefore leaves the writer thread blocked until the deadline kills it.
        let pcm = vec![0; MAX_SAMPLES];
        assert_eq!(
            session
                .decode(&pcm, Duration::from_millis(100), &cancelled)
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(session.child.is_none(), "failed decode reaps its child");
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_kills_helper_while_writer_is_blocked() {
        use std::{
            os::unix::fs::PermissionsExt,
            sync::{Arc, atomic::AtomicBool},
        };

        let directory = tempfile::tempdir().unwrap();
        let helper = directory.path().join("blocked-parakeet");
        std::fs::write(
            &helper,
            r##"#!/bin/sh
printf '\075\000\000\000{"ready":true,"backend":"cpu","model":"parakeet-tdt-0.6b-v3"}'
exec sleep 30
"##,
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&helper, permissions).unwrap();

        let cancelled = Arc::new(AtomicBool::new(false));
        let mut session = ParakeetSession::new(
            &helper,
            directory.path(),
            directory.path(),
            Duration::from_secs(2),
            &cancelled,
        )
        .unwrap();
        let cancel_signal = Arc::clone(&cancelled);
        let cancellation = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            cancel_signal.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let pcm = vec![0; MAX_SAMPLES];
        assert_eq!(
            session
                .decode(&pcm, Duration::from_secs(5), &cancelled)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        cancellation.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(session.child.is_none(), "cancelled decode reaps its child");
    }
}
