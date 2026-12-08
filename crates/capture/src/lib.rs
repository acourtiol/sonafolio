use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{FromSample, Sample, SizedSample, Stream, StreamConfig};
use std::io;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::{Duration, Instant};

mod activity;
pub use activity::{
    AudioActivity, MicrophoneActivity, microphone_activity, playback_activity,
    process_audio_identity_matches, supports_microphone_activity,
};
mod app_mute;
pub use app_mute::{
    MeetingAppMute, MeetingMicrophoneState, MeetingMuteAccess, meeting_app_mute,
    meeting_mute_access, request_meeting_mute_access,
};
mod device_mute;
pub use device_mute::DeviceMuteUpdate;
use device_mute::DeviceMuteWatch;
mod input;
pub use input::{Microphone, MicrophoneInventory, MicrophoneSelection, microphones};
mod teams;
pub use teams::{
    CaptureWindow, PixelRegion, PresentationSource, SlideFrame, SlideRegion, TeamsSlideSource,
    TeamsWindow, presentation_windows, supports_presentations, supports_teams_slides,
    teams_speaker_name, teams_windows,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSource {
    Microphone,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteTarget {
    None,
    System,
    Process(u32),
    /// The recorder receives the remote leg from its paired browser transport.
    Browser,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessChoice {
    pub pid: u32,
    pub name: String,
}

/// Enumerate known meeting processes for which Sonafolio supports isolated capture.
pub fn running_processes() -> io::Result<Vec<ProcessChoice>> {
    #[cfg(windows)]
    {
        process::running_processes()
    }
    #[cfg(target_os = "macos")]
    {
        Ok(tap::running_processes())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Ok(Vec::new())
    }
}

#[derive(Debug)]
pub struct CapturePacket {
    pub source: AudioSource,
    pub elapsed: Duration,
    pub sample_rate: u32,
    pub samples: Vec<f32>,
}

#[derive(Debug)]
pub enum CaptureEvent {
    Packet(CapturePacket),
    Fault {
        source: AudioSource,
        message: String,
    },
}

pub struct Capture {
    microphone: Option<Stream>,
    microphone_mute_watch: Option<DeviceMuteWatch>,
    sender: SyncSender<CaptureEvent>,
    epoch: Instant,
    native_target: RemoteTarget,
    #[cfg(target_os = "linux")]
    _monitor: Option<Stream>,
    #[cfg(windows)]
    _process: Option<process::ProcessCapture>,
    #[cfg(target_os = "macos")]
    _tap: Option<tap::Tap>,
    #[cfg(windows)]
    _input_apartment: windows_audio::Apartment,
}

fn error(message: impl std::fmt::Display) -> io::Error {
    io::Error::other(message.to_string())
}

fn microphone_host() -> cpal::Host {
    #[cfg(target_os = "linux")]
    {
        cpal::host_from_id(cpal::HostId::Alsa).expect("ALSA host is available")
    }
    #[cfg(not(target_os = "linux"))]
    {
        cpal::default_host()
    }
}

#[cfg(target_os = "linux")]
pub fn playback_monitor_available() -> bool {
    linux_monitor::default_monitor().is_ok()
}

impl Capture {
    /// Monotonic origin shared by all packets from this capture instance.
    pub fn packet_epoch(&self) -> Instant {
        self.epoch
    }

    /// System loopback uses WASAPI on Windows and Core Audio taps on macOS 15+.
    pub fn supports_system_audio() -> bool {
        cfg!(any(windows, target_os = "macos", target_os = "linux"))
    }

    /// Capture the default microphone and, when requested, system playback.
    /// The caller chooses when to invoke this method and consumes events from a bounded queue.
    pub fn start(system_audio: bool, sender: SyncSender<CaptureEvent>) -> io::Result<Self> {
        Self::start_with_target(
            if system_audio {
                RemoteTarget::System
            } else {
                RemoteTarget::None
            },
            sender,
        )
    }

    pub fn start_with_target(
        target: RemoteTarget,
        sender: SyncSender<CaptureEvent>,
    ) -> io::Result<Self> {
        Self::start_with_target_and_microphone(target, None, sender).map(|(capture, _)| capture)
    }

    /// Capture using a persisted CPAL device ID when it is still available.
    /// A missing or no-longer-input-capable pinned device falls back to the current default.
    pub fn start_with_target_and_microphone(
        target: RemoteTarget,
        requested_id: Option<&str>,
        sender: SyncSender<CaptureEvent>,
    ) -> io::Result<(Self, MicrophoneSelection)> {
        let (capture, selection) = Self::start_internal(target, requested_id, true, sender)?;
        Ok((capture, selection.expect("microphone requested")))
    }

    /// Start only the meeting/system leg. The caller can open the microphone later without
    /// rebuilding or interrupting the remote source.
    pub fn start_without_microphone(
        target: RemoteTarget,
        sender: SyncSender<CaptureEvent>,
    ) -> io::Result<Self> {
        Self::start_internal(target, None, false, sender).map(|(capture, _)| capture)
    }

    fn start_internal(
        target: RemoteTarget,
        requested_id: Option<&str>,
        include_microphone: bool,
        sender: SyncSender<CaptureEvent>,
    ) -> io::Result<(Self, Option<MicrophoneSelection>)> {
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        if matches!(target, RemoteTarget::System | RemoteTarget::Process(_)) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "System audio capture is unavailable on this platform.",
            ));
        }
        #[cfg(windows)]
        let input_apartment = windows_audio::Apartment::for_microphone()?;
        let host = microphone_host();
        let epoch = Instant::now();
        let (microphone, microphone_selection) = if include_microphone {
            let (device, selection) = input::resolve(&host, requested_id)?;
            (
                Some(build_microphone(&device, epoch, sender.clone())?),
                Some(selection),
            )
        } else {
            (None, None)
        };
        #[cfg(windows)]
        let process = process::LoopbackScope::for_target(target)
            .map(|scope| process::ProcessCapture::start(scope, epoch, sender.clone()))
            .transpose()?;
        #[cfg(target_os = "macos")]
        let tap = match target {
            RemoteTarget::None | RemoteTarget::Browser => None,
            RemoteTarget::System => Some(tap::Tap::start(None, epoch, sender.clone())?),
            RemoteTarget::Process(pid) => Some(tap::Tap::start(Some(pid), epoch, sender.clone())?),
        };
        #[cfg(target_os = "linux")]
        let monitor = match target {
            RemoteTarget::System => Some(linux_monitor::start(epoch, sender.clone())?),
            RemoteTarget::Process(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Isolated application audio is unavailable on Linux.",
                ));
            }
            RemoteTarget::None | RemoteTarget::Browser => None,
        };
        if let Some(stream) = &microphone {
            stream.play().map_err(error)?;
        }
        let microphone_mute_watch = microphone_selection
            .as_ref()
            .and_then(|selection| DeviceMuteWatch::start(&selection.actual.id));
        Ok((
            Self {
                microphone,
                microphone_mute_watch,
                sender,
                epoch,
                native_target: target,
                #[cfg(target_os = "linux")]
                _monitor: monitor,
                #[cfg(windows)]
                _process: process,
                #[cfg(target_os = "macos")]
                _tap: tap,
                #[cfg(windows)]
                _input_apartment: input_apartment,
            },
            microphone_selection,
        ))
    }

    /// Stop and release only the local microphone input device. Meeting/system capture remains
    /// active. Dropping the stream shuts down future callbacks; already queued packets remain
    /// available to the recorder for an orderly boundary drain.
    pub fn stop_microphone(&mut self) {
        self.microphone.take();
        self.microphone_mute_watch.take();
    }

    /// Re-resolve the requested device and start a fresh microphone stream. The stream is installed
    /// only after build and play succeed, so an error leaves the capture muted and retryable.
    pub fn start_microphone(
        &mut self,
        requested_id: Option<&str>,
    ) -> io::Result<MicrophoneSelection> {
        if self.microphone.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "The microphone is already capturing.",
            ));
        }
        let host = microphone_host();
        let (device, selection) = input::resolve(&host, requested_id)?;
        let stream = build_microphone(&device, self.epoch, self.sender.clone())?;
        stream.play().map_err(error)?;
        self.microphone = Some(stream);
        self.microphone_mute_watch = DeviceMuteWatch::start(&selection.actual.id);
        Ok(selection)
    }

    pub fn microphone_is_running(&self) -> bool {
        self.microphone.is_some()
    }

    /// Rebuild only the selected native meeting/system capture source. This never changes the
    /// microphone stream and deliberately refuses Browser, which must be re-paired by its user.
    pub fn restart_remote(&mut self, target: RemoteTarget) -> io::Result<()> {
        if matches!(target, RemoteTarget::None | RemoteTarget::Browser) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "This remote source cannot be restarted as native audio capture.",
            ));
        }
        #[cfg(target_os = "linux")]
        if target != RemoteTarget::System {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Isolated application audio is unavailable on Linux.",
            ));
        }
        let previous = self.native_target;
        #[cfg(windows)]
        drop(self._process.take());
        #[cfg(target_os = "macos")]
        drop(self._tap.take());
        #[cfg(target_os = "linux")]
        drop(self._monitor.take());
        match self.open_native(target) {
            Ok(()) => {
                self.native_target = target;
                Ok(())
            }
            Err(error) => {
                if matches!(previous, RemoteTarget::System | RemoteTarget::Process(_)) {
                    let _ = self.open_native(previous);
                }
                Err(error)
            }
        }
    }

    fn open_native(&mut self, target: RemoteTarget) -> io::Result<()> {
        match target {
            RemoteTarget::System | RemoteTarget::Process(_) => {
                #[cfg(windows)]
                {
                    let scope =
                        process::LoopbackScope::for_target(target).expect("native loopback target");
                    self._process = Some(process::ProcessCapture::restart_async(
                        scope,
                        self.epoch,
                        self.sender.clone(),
                    )?);
                    Ok(())
                }
                #[cfg(target_os = "macos")]
                {
                    let pid = match target {
                        RemoteTarget::Process(pid) => Some(pid),
                        _ => None,
                    };
                    let tap = tap::Tap::start(pid, self.epoch, self.sender.clone())?;
                    self._tap = Some(tap);
                    Ok(())
                }
                #[cfg(target_os = "linux")]
                {
                    if target != RemoteTarget::System {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            "Isolated application audio is unavailable on Linux.",
                        ));
                    }
                    let monitor = linux_monitor::start(self.epoch, self.sender.clone())?;
                    self._monitor = Some(monitor);
                    Ok(())
                }
                #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
                {
                    Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "System and process audio capture are unavailable on this platform.",
                    ))
                }
            }
            RemoteTarget::None | RemoteTarget::Browser => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "This remote source cannot be restarted as native audio capture.",
            )),
        }
    }

    /// Read mute notifications for the currently opened input device.
    pub fn microphone_device_mute_updates(&self) -> impl Iterator<Item = DeviceMuteUpdate> + '_ {
        self.microphone_mute_watch
            .iter()
            .flat_map(DeviceMuteWatch::updates)
    }
}

#[cfg(target_os = "linux")]
mod linux_monitor;
#[cfg(windows)]
mod process;
#[cfg(target_os = "macos")]
mod tap;
#[cfg(windows)]
mod windows_audio;

fn build_microphone(
    device: &cpal::Device,
    epoch: Instant,
    sender: SyncSender<CaptureEvent>,
) -> io::Result<Stream> {
    let supported = device.default_input_config().map_err(error)?;
    let config: StreamConfig = supported.into();
    match supported.sample_format() {
        cpal::SampleFormat::F32 => {
            build_typed::<f32>(device, &config, epoch, sender, AudioSource::Microphone)
        }
        cpal::SampleFormat::I16 => {
            build_typed::<i16>(device, &config, epoch, sender, AudioSource::Microphone)
        }
        cpal::SampleFormat::U16 => {
            build_typed::<u16>(device, &config, epoch, sender, AudioSource::Microphone)
        }
        cpal::SampleFormat::I32 => {
            build_typed::<i32>(device, &config, epoch, sender, AudioSource::Microphone)
        }
        cpal::SampleFormat::U32 => {
            build_typed::<u32>(device, &config, epoch, sender, AudioSource::Microphone)
        }
        other => Err(error(format!("Unsupported capture sample format: {other}"))),
    }
}

fn build_typed<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    epoch: Instant,
    sender: SyncSender<CaptureEvent>,
    source: AudioSource,
) -> io::Result<Stream>
where
    T: SizedSample + Sample,
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels);
    let rate = config.sample_rate;
    if channels == 0 || rate == 0 {
        return Err(error("Invalid audio device configuration"));
    }
    let errors = sender.clone();
    let mut dropped = false;
    device
        .build_input_stream(
            *config,
            move |data: &[T], _| {
                if dropped {
                    match sender.try_send(CaptureEvent::Fault {
                        source,
                        message: "Audio frames were lost because the recording queue was full."
                            .into(),
                    }) {
                        Ok(()) => dropped = false,
                        Err(TrySendError::Full(_)) => return,
                        Err(TrySendError::Disconnected(_)) => return,
                    }
                }
                let samples: Vec<f32> = data
                    .chunks_exact(channels)
                    .map(|frame| {
                        frame
                            .iter()
                            .map(|sample| f32::from_sample(*sample))
                            .sum::<f32>()
                            / channels as f32
                    })
                    .collect();
                let duration = Duration::from_secs_f64(samples.len() as f64 / rate as f64);
                let elapsed = epoch.elapsed().saturating_sub(duration);
                if let Err(TrySendError::Full(_)) =
                    sender.try_send(CaptureEvent::Packet(CapturePacket {
                        source,
                        elapsed,
                        sample_rate: rate,
                        samples,
                    }))
                {
                    dropped = true;
                }
            },
            move |err| {
                let _ = errors.try_send(CaptureEvent::Fault {
                    source,
                    message: err.to_string(),
                });
            },
            None,
        )
        .map_err(error)
}
