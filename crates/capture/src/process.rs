use super::{AudioSource, CaptureEvent, CapturePacket, ProcessChoice, RemoteTarget, error};
use crate::windows_audio::Apartment;
use std::{
    collections::VecDeque,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use wasapi::{AudioClient, Direction, SampleType, StreamMode, WaveFormat};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

pub(super) fn running_processes() -> io::Result<Vec<ProcessChoice>> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let result = (|| {
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snapshot, &mut entry) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut choices = Vec::new();
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let executable = String::from_utf16_lossy(&entry.szExeFile[..end]);
                let name = match executable.to_ascii_lowercase().as_str() {
                    "zoom.exe" => Some("Zoom"),
                    "ciscocollabhost.exe" | "webex.exe" => Some("Webex"),
                    _ => None,
                };
                if let Some(name) = name {
                    choices.push(ProcessChoice {
                        pid: entry.th32ProcessID,
                        name: name.into(),
                    });
                }
                if Process32NextW(snapshot, &mut entry) == 0 {
                    let code = GetLastError();
                    if code != ERROR_NO_MORE_FILES {
                        return Err(io::Error::from_raw_os_error(code as i32));
                    }
                    break;
                }
            }
            choices.sort_by(|a, b| (&a.name, a.pid).cmp(&(&b.name, b.pid)));
            choices.dedup_by_key(|item| item.pid);
            Ok(choices)
        })();
        CloseHandle(snapshot);
        result
    }
}

#[derive(Clone, Copy)]
pub(super) enum LoopbackScope {
    Process(u32),
    System,
}

impl LoopbackScope {
    pub(super) fn for_target(target: RemoteTarget) -> Option<Self> {
        match target {
            RemoteTarget::Process(pid) => Some(Self::Process(pid)),
            RemoteTarget::System => Some(Self::System),
            RemoteTarget::None | RemoteTarget::Browser => None,
        }
    }

    fn application(self) -> (u32, bool) {
        match self {
            Self::Process(pid) => (pid, true),
            // WASAPI applies this exclusion across all output endpoints.
            Self::System => (std::process::id(), false),
        }
    }
}

pub(super) struct ProcessCapture {
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    join_on_drop: bool,
}

impl ProcessCapture {
    pub(super) fn start(
        scope: LoopbackScope,
        epoch: Instant,
        events: SyncSender<CaptureEvent>,
    ) -> io::Result<Self> {
        Self::spawn(scope, epoch, events, true)
    }

    /// Retry the selected source without waiting for WASAPI activation. Startup failures are
    /// delivered on the normal capture event channel so the recorder worker remains responsive.
    pub(super) fn restart_async(
        scope: LoopbackScope,
        epoch: Instant,
        events: SyncSender<CaptureEvent>,
    ) -> io::Result<Self> {
        Self::spawn(scope, epoch, events, false)
    }

    fn spawn(
        scope: LoopbackScope,
        epoch: Instant,
        events: SyncSender<CaptureEvent>,
        wait_for_ready: bool,
    ) -> io::Result<Self> {
        if matches!(scope, LoopbackScope::Process(0)) {
            return Err(error("A process ID is required"));
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let ready_tx = wait_for_ready.then_some(ready_tx);
        let handle = thread::Builder::new()
            .name(if wait_for_ready {
                "process-audio".into()
            } else {
                "process-audio-restart".into()
            })
            .spawn(move || {
                let result = run(scope, epoch, &stop, &events, &ready_tx);
                if let Err(message) = result {
                    if let Some(ready) = &ready_tx {
                        let _ = ready.try_send(Err(message.clone()));
                    }
                    let _ = events.try_send(CaptureEvent::Fault {
                        source: AudioSource::System,
                        message,
                    });
                }
            })?;
        if !wait_for_ready {
            return Ok(Self {
                stopped,
                thread: Some(handle),
                join_on_drop: false,
            });
        }
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(Self {
                stopped,
                thread: Some(handle),
                join_on_drop: true,
            }),
            Ok(Err(message)) => {
                let _ = handle.join();
                Err(error(message))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = handle.join();
                Err(error("Audio loopback stopped during initialization"))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                stopped.store(true, Ordering::Release);
                Err(error("Audio loopback activation timed out"))
            }
        }
    }
}

impl Drop for ProcessCapture {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            if self.join_on_drop {
                let _ = thread.join();
            } else {
                // Activation may still be inside a Windows API call. Hand the join to a
                // reaper so recorder stop/power handling never waits for a stuck HAL call.
                let _ = std::thread::Builder::new()
                    .name("process-audio-cleanup".into())
                    .spawn(move || {
                        let _ = thread.join();
                    });
            }
        }
    }
}

fn run(
    scope: LoopbackScope,
    epoch: Instant,
    stopped: &AtomicBool,
    events: &SyncSender<CaptureEvent>,
    ready: &Option<SyncSender<Result<(), String>>>,
) -> Result<(), String> {
    let _apartment = Apartment::initialize().map_err(|error| error.to_string())?;
    let client = configured_client(scope)?;
    let event = client
        .set_get_eventhandle()
        .map_err(|error| format!("Could not register the loopback event: {error}"))?;
    let capture = client
        .get_audiocaptureclient()
        .map_err(|error| format!("Could not open the loopback buffer: {error}"))?;
    client
        .start_stream()
        .map_err(|error| format!("Could not start the loopback stream: {error}"))?;
    if let Some(ready) = ready {
        let _ = ready.send(Ok(()));
    }
    let mut dropped = false;
    while !stopped.load(Ordering::Acquire) {
        while capture
            .get_next_packet_size()
            .map_err(|e| e.to_string())?
            .unwrap_or(0)
            > 0
        {
            let mut bytes = VecDeque::new();
            let info = capture
                .read_from_device_to_deque(&mut bytes)
                .map_err(|e| e.to_string())?;
            if info.flags.data_discontinuity || info.flags.timestamp_error {
                let _ = events.try_send(CaptureEvent::Fault {
                    source: AudioSource::System,
                    message: "Windows reported an audio discontinuity or timestamp error.".into(),
                });
            }
            if dropped {
                match events.try_send(CaptureEvent::Fault {
                    source: AudioSource::System,
                    message: "Audio frames were lost because the recording queue was full.".into(),
                }) {
                    Ok(()) => dropped = false,
                    Err(TrySendError::Full(_)) => continue,
                    Err(TrySendError::Disconnected(_)) => {
                        stopped.store(true, Ordering::Release);
                        break;
                    }
                }
            }
            let bytes: Vec<u8> = bytes.into();
            let (frames, _) = bytes.as_chunks::<8>();
            let samples: Vec<f32> = frames
                .iter()
                .map(|frame| {
                    let left = f32::from_le_bytes(frame[0..4].try_into().unwrap());
                    let right = f32::from_le_bytes(frame[4..8].try_into().unwrap());
                    (left + right) * 0.5
                })
                .collect();
            let elapsed = epoch
                .elapsed()
                .saturating_sub(Duration::from_secs_f64(samples.len() as f64 / 48_000.0));
            match events.try_send(CaptureEvent::Packet(CapturePacket {
                source: AudioSource::System,
                elapsed,
                sample_rate: 48_000,
                samples,
            })) {
                Err(TrySendError::Full(_)) => dropped = true,
                Err(TrySendError::Disconnected(_)) => {
                    stopped.store(true, Ordering::Release);
                    break;
                }
                Ok(()) => {}
            }
        }
        let _ = event.wait_for_event(50);
    }
    client.stop_stream().map_err(|e| e.to_string())?;
    Ok(())
}

fn configured_client(scope: LoopbackScope) -> Result<AudioClient, String> {
    let (pid, include_tree) = scope.application();
    let format = WaveFormat::new(32, 32, SampleType::Float, 48_000, 2, None);
    let mut client = AudioClient::new_application_loopback_client(pid, include_tree)
        .join()
        .map_err(|error| format!("Could not activate audio loopback: {error}"))?;
    client
        .initialize_client(
            &format,
            Direction::Capture,
            StreamMode::EventsShared {
                autoconvert: true,
                buffer_duration_hns: 0,
            },
            None,
        )
        .map_err(|error| format!("Could not configure audio loopback: {error}"))?;
    Ok(client)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_isolate_the_selected_app_or_exclude_sonafolio() {
        assert_eq!(
            LoopbackScope::for_target(RemoteTarget::Process(42))
                .unwrap()
                .application(),
            (42, true),
        );
        assert_eq!(
            LoopbackScope::for_target(RemoteTarget::System)
                .unwrap()
                .application(),
            (std::process::id(), false),
        );
        assert!(LoopbackScope::for_target(RemoteTarget::Browser).is_none());
    }

    #[test]
    #[ignore = "initializes the native Windows system loopback client without starting or sampling it"]
    fn native_system_loopback_client_accepts_the_exclusion_scope() {
        let _apartment = Apartment::initialize().unwrap();
        let client = configured_client(LoopbackScope::System).unwrap();
        let _event = client.set_get_eventhandle().unwrap();
        let _capture = client.get_audiocaptureclient().unwrap();
    }

    #[test]
    #[ignore = "reads isolated samples from the controlled SONAFOLIO_TEST_PLAYBACK_PID fixture"]
    fn native_isolated_loopback_reads_controlled_playback() {
        let pid = std::env::var("SONAFOLIO_TEST_PLAYBACK_PID")
            .expect("provide the controlled playback process")
            .parse::<u32>()
            .unwrap();
        let (sender, events) = mpsc::sync_channel(64);
        let _stream =
            ProcessCapture::start(LoopbackScope::Process(pid), Instant::now(), sender).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let Ok(event) = events.recv_timeout(left) else {
                break;
            };
            if matches!(event, CaptureEvent::Packet(packet) if !packet.samples.is_empty()) {
                return;
            }
        }
        panic!("no frames from controlled playback");
    }
}
