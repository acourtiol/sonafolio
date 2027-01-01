use crate::{
    CAPTURE_EVENT_CAPACITY, Control, Progress, RemoteTarget, browser::BrowserSession, handle,
    running_processes, samples_duration, speaker_hints, store::SessionWriter, update,
};
use sonafolio_capture::{
    AudioSource, Capture, CaptureEvent, CapturePacket, process_audio_identity_matches,
};
use std::{
    io,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// A native playback input failed to open before capture began.
#[derive(Debug)]
pub struct PlaybackOpenError(io::Error);

impl std::fmt::Display for PlaybackOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for PlaybackOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// A resolved recording source. Process targets retain the OS identity used to select the PID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteAudio {
    pub target: RemoteTarget,
    pub app: Option<String>,
    pub playback_identity: Option<String>,
    pub automatic_system_fallback: bool,
}

impl Default for RemoteAudio {
    fn default() -> Self {
        Self {
            target: RemoteTarget::None,
            app: None,
            playback_identity: None,
            automatic_system_fallback: false,
        }
    }
}

impl RemoteAudio {
    pub fn isolated_process(&self) -> Option<crate::ProcessChoice> {
        match (self.target, &self.app) {
            (RemoteTarget::Process(pid), Some(name)) => Some(crate::ProcessChoice {
                pid,
                name: name.clone(),
            }),
            _ => None,
        }
    }

    pub(crate) fn is_native(&self) -> bool {
        matches!(self.target, RemoteTarget::System | RemoteTarget::Process(_))
    }

    pub(crate) fn same_stream(&self, other: &Self) -> bool {
        self.target == other.target
            && (!matches!(self.target, RemoteTarget::Process(_))
                || (self.app == other.app && self.playback_identity == other.playback_identity))
    }

    fn verify(&self) -> io::Result<()> {
        let RemoteTarget::Process(pid) = self.target else {
            return Ok(());
        };
        let matches = match self.playback_identity.as_deref() {
            Some(identity) => process_audio_identity_matches(pid, identity)?,
            None => running_processes()?
                .iter()
                .any(|process| process.pid == pid && self.app.as_deref() == Some(&process.name)),
        };
        if matches {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "The selected meeting app is no longer running. Choose its current process.",
            ))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteChange {
    Applied,
    OnResume,
}

pub(crate) type Reply = Sender<io::Result<RemoteChange>>;

pub(crate) struct MeetingCapture {
    pub(crate) current: RemoteAudio,
    pub(crate) on_resume: Option<RemoteAudio>,
    pub(crate) native: Option<NativeInput>,
    pub(crate) browser: Option<BrowserSession>,
    opening: Option<PendingChange>,
    pairing_code: String,
    commands: Sender<Control>,
    pairing_approval: Arc<sonafolio_browser_bridge::PairingApproval>,
}

struct PendingChange {
    source: RemoteAudio,
    opening: Opening,
    ack: Reply,
}

pub(crate) struct ReadyChange {
    source: RemoteAudio,
    native: Option<NativeInput>,
    keep_stream: bool,
    ack: Reply,
}

impl MeetingCapture {
    pub(crate) fn start(
        source: RemoteAudio,
        companion: bool,
        pairing_code: String,
        writer: &SessionWriter,
        clock: Instant,
        commands: Sender<Control>,
        pairing_approval: Arc<sonafolio_browser_bridge::PairingApproval>,
    ) -> io::Result<Self> {
        let native = Opening::open(&source, clock)
            .map_err(|error| io::Error::new(error.kind(), PlaybackOpenError(error)))?;
        let browser = (companion || source.target == RemoteTarget::Browser)
            .then(|| {
                BrowserSession::start(
                    writer,
                    clock,
                    source.target,
                    pairing_code.clone(),
                    commands.clone(),
                    Arc::clone(&pairing_approval),
                )
            })
            .transpose()?;
        Ok(Self {
            current: source,
            on_resume: None,
            native,
            browser,
            opening: None,
            pairing_code,
            commands,
            pairing_approval,
        })
    }

    pub(crate) fn request(
        &mut self,
        source: RemoteAudio,
        paused: bool,
        clock: Instant,
        state: &Mutex<Progress>,
        ack: Reply,
    ) -> Option<ReadyChange> {
        if paused {
            self.on_resume = (self.current != source).then_some(source);
            update(state, |progress| {
                progress.remote_on_resume.clone_from(&self.on_resume)
            });
            let _ = ack.send(Ok(RemoteChange::OnResume));
        } else if self.opening.is_some() {
            let _ = ack.send(Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Another meeting audio source is still opening.",
            )));
        } else if self.current == source {
            let _ = ack.send(Ok(RemoteChange::Applied));
        } else if self.current.same_stream(&source) || !source.is_native() {
            return Some(ReadyChange {
                keep_stream: self.current.same_stream(&source),
                source,
                native: None,
                ack,
            });
        } else {
            match Opening::start(source.clone(), clock) {
                Ok(opening) => {
                    self.opening = Some(PendingChange {
                        source,
                        opening,
                        ack,
                    })
                }
                Err(error) => {
                    let _ = ack.send(Err(error));
                }
            }
        }
        None
    }

    pub(crate) fn poll(&mut self) -> Option<ReadyChange> {
        let result = self.opening.as_ref()?.opening.poll()?;
        let pending = self.opening.take().expect("checked above");
        match result {
            Ok(offset) => Some(ReadyChange {
                source: pending.source,
                native: Some(pending.opening.finish(offset)),
                keep_stream: false,
                ack: pending.ack,
            }),
            Err(error) => {
                let _ = pending.ack.send(Err(error));
                None
            }
        }
    }

    pub(crate) fn cancel_preparation(&mut self, reason: &'static str) {
        if let Some(pending) = self.opening.take() {
            let _ = pending
                .ack
                .send(Err(io::Error::new(io::ErrorKind::Interrupted, reason)));
        }
    }

    pub(crate) fn apply(
        &mut self,
        change: ReadyChange,
        writer: &mut SessionWriter,
        clock: Instant,
        state: &Mutex<Progress>,
        hints: &mut speaker_hints::Timeline,
    ) -> io::Result<bool> {
        let ReadyChange {
            source,
            mut native,
            keep_stream,
            ack,
        } = change;
        if let Err(error) = self.prepare(&source, writer, clock, false) {
            let _ = ack.send(Err(error));
            return Ok(false);
        }
        let at = writer.remote_switch_time(clock.elapsed());
        // Disk errors after the commit boundary are recording errors and follow crash recovery.
        if !keep_stream {
            if let Some(previous) = self.native.take() {
                previous.stop(writer, state, at, true)?;
            }
            if self.current.target == RemoteTarget::Browser
                && let Some(browser) = &mut self.browser
            {
                browser.set_tab_audio(false, at);
                browser.drain_through(writer, hints, Some(at))?;
                hints.clear_channel(
                    speaker_hints::Channel::Browser,
                    at.as_millis().min(u128::from(u64::MAX)) as u64,
                );
            }
            if let Some(candidate) = &mut native {
                candidate.start_at(at);
            }
            self.native = native;
        }
        self.adopt(source, writer, at, state);
        if !keep_stream {
            self.enable_browser(at);
        }
        crate::checkpoint(writer, clock.elapsed(), state)?;
        let _ = ack.send(Ok(RemoteChange::Applied));
        Ok(!keep_stream)
    }

    fn prepare(
        &mut self,
        source: &RemoteAudio,
        writer: &mut SessionWriter,
        clock: Instant,
        paused: bool,
    ) -> io::Result<()> {
        let mut browser = (source.target == RemoteTarget::Browser && self.browser.is_none())
            .then(|| {
                BrowserSession::start(
                    writer,
                    clock,
                    RemoteTarget::None,
                    self.pairing_code.clone(),
                    self.commands.clone(),
                    Arc::clone(&self.pairing_approval),
                )
            })
            .transpose()?;
        writer.prepare_remote_track(source.target)?;
        if let Some(bridge) = &mut browser {
            bridge.set_paused(paused);
            self.browser = browser;
        }
        Ok(())
    }

    pub(crate) fn open_on_resume(&self, clock: Instant) -> io::Result<Option<NativeInput>> {
        Opening::open(self.on_resume.as_ref().unwrap_or(&self.current), clock)
    }

    pub(crate) fn resume(
        &mut self,
        mut native: Option<NativeInput>,
        writer: &mut SessionWriter,
        clock: Instant,
        state: &Mutex<Progress>,
    ) -> io::Result<Duration> {
        let source = self.on_resume.as_ref().unwrap_or(&self.current).clone();
        self.prepare(&source, writer, clock, true)?;
        let at = writer.remote_switch_time(clock.elapsed());
        if let Some(stream) = &mut native {
            stream.start_at(at);
        }
        self.native = native;
        if self.on_resume.take().is_some() {
            self.adopt(source, writer, at, state);
        }
        self.enable_browser(at);
        if let Some(browser) = &mut self.browser {
            browser.set_paused(false);
        }
        Ok(at)
    }

    fn enable_browser(&mut self, at: Duration) {
        if let Some(browser) = &mut self.browser {
            browser.set_tab_audio(self.current.target == RemoteTarget::Browser, at);
        }
    }

    fn adopt(
        &mut self,
        source: RemoteAudio,
        writer: &mut SessionWriter,
        at: Duration,
        state: &Mutex<Progress>,
    ) {
        writer.record_remote_change(at, &source);
        self.current = source;
        update(state, |progress| {
            progress.remote.clone_from(&self.current);
            progress.remote_on_resume = None;
            progress.browser_companion = self.browser.is_some();
        });
    }
}

/// A native leg owns its thread-affine capture, independent of the microphone and writer.
/// A dropped preparation closes the command channel, even if the OS is still opening it.
pub(crate) struct Opening {
    ready: Receiver<io::Result<Duration>>,
    input: NativeInput,
}

impl Opening {
    pub(crate) fn start(source: RemoteAudio, clock: Instant) -> io::Result<Self> {
        debug_assert!(source.is_native());
        let (sender, frames) = mpsc::sync_channel(CAPTURE_EVENT_CAPACITY);
        let (commands, requests) = mpsc::channel();
        let (result, ready) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("sonafolio-meeting-audio".into())
            .spawn(move || {
                let mut capture = match source
                    .verify()
                    .and_then(|()| Capture::start_without_microphone(source.target, sender.clone()))
                {
                    Ok(capture) => capture,
                    Err(error) => {
                        let _ = result.send(Err(error));
                        return;
                    }
                };
                let offset = capture.packet_epoch().saturating_duration_since(clock);
                if result.send(Ok(offset)).is_err() {
                    return;
                }
                for () in requests {
                    if let Err(error) = source
                        .verify()
                        .and_then(|()| capture.restart_remote(source.target))
                    {
                        let _ = sender.try_send(CaptureEvent::Fault {
                            source: AudioSource::System,
                            message: format!("Could not restart meeting audio capture: {error}"),
                        });
                    }
                }
            })?;
        Ok(Self {
            ready,
            input: NativeInput {
                commands,
                worker,
                frames,
                offset: Duration::ZERO,
                from: Duration::ZERO,
            },
        })
    }

    pub(crate) fn open(source: &RemoteAudio, clock: Instant) -> io::Result<Option<NativeInput>> {
        if !source.is_native() {
            return Ok(None);
        }
        let opening = Self::start(source.clone(), clock)?;
        let offset = opening.ready.recv().map_err(|_| stopped())??;
        Ok(Some(opening.finish(offset)))
    }

    pub(crate) fn poll(&self) -> Option<io::Result<Duration>> {
        match self.ready.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(stopped())),
        }
    }

    pub(crate) fn finish(mut self, offset: Duration) -> NativeInput {
        self.input.offset = offset;
        self.input
    }
}

pub(crate) struct NativeInput {
    commands: Sender<()>,
    worker: JoinHandle<()>,
    frames: Receiver<CaptureEvent>,
    offset: Duration,
    from: Duration,
}

impl NativeInput {
    pub(crate) fn restart(&self) -> io::Result<()> {
        self.commands.send(()).map_err(|_| stopped())
    }

    pub(crate) fn start_at(&mut self, at: Duration) {
        self.from = at;
    }

    pub(crate) fn read(&self) -> Option<CaptureEvent> {
        for event in self.frames.try_iter().take(CAPTURE_EVENT_CAPACITY) {
            if let Some(event) = session_event(event, self.offset, self.from, None) {
                return Some(event);
            }
        }
        None
    }

    pub(crate) fn stop(
        self,
        writer: &mut crate::store::SessionWriter,
        state: &std::sync::Mutex<crate::Progress>,
        at: Duration,
        switching: bool,
    ) -> io::Result<()> {
        drop(self.commands);
        if !switching {
            let _ = self.worker.join();
        }
        for event in self.frames.try_iter().take(CAPTURE_EVENT_CAPACITY) {
            // Faults sent during an intentional switch belong to the retired source.
            if switching && matches!(event, CaptureEvent::Fault { .. }) {
                continue;
            }
            if let Some(event) =
                session_event(event, self.offset, self.from, switching.then_some(at))
            {
                handle(event, writer, Duration::ZERO, at, state)?;
            }
        }
        Ok(())
    }
}

fn session_event(
    event: CaptureEvent,
    offset: Duration,
    from: Duration,
    until: Option<Duration>,
) -> Option<CaptureEvent> {
    match event {
        CaptureEvent::Packet(mut packet) => {
            packet.elapsed = offset.saturating_add(packet.elapsed);
            clip_packet(&mut packet, from, until).then_some(CaptureEvent::Packet(packet))
        }
        fault => Some(fault),
    }
}

/// Clip at an output boundary using the packet's input sample rate.
pub(crate) fn clip_packet(
    packet: &mut CapturePacket,
    from: Duration,
    until: Option<Duration>,
) -> bool {
    let rate = u128::from(packet.sample_rate);
    if rate == 0 {
        return false;
    }
    let length = packet.samples.len();
    let begin = (from.saturating_sub(packet.elapsed).as_nanos() * rate)
        .div_ceil(1_000_000_000)
        .min(length as u128) as usize;
    let end = until.map_or(length, |limit| {
        ((limit.saturating_sub(packet.elapsed).as_nanos() * rate) / 1_000_000_000)
            .min(length as u128) as usize
    });
    if begin >= end {
        return false;
    }
    packet.samples.truncate(end);
    if begin > 0 {
        packet.samples.drain(..begin);
        packet.elapsed += samples_duration(begin as u64, packet.sample_rate);
    }
    true
}

fn stopped() -> io::Error {
    io::Error::new(
        io::ErrorKind::BrokenPipe,
        "The meeting audio worker stopped.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_meeting_source_does_not_fall_back_to_system_audio() {
        assert!(
            Opening::open(&RemoteAudio::default(), Instant::now())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn keeps_only_samples_between_source_switch_boundaries() {
        let mut packet = CapturePacket {
            source: AudioSource::System,
            elapsed: Duration::from_millis(100),
            sample_rate: 16_000,
            samples: (0..160).map(|sample| sample as f32).collect(),
        };
        assert!(clip_packet(
            &mut packet,
            Duration::from_millis(102),
            Some(Duration::from_millis(107)),
        ));
        assert_eq!(packet.elapsed, Duration::from_millis(102));
        assert_eq!(packet.samples.len(), 80);
        assert_eq!(packet.samples.first(), Some(&32.0));
        assert_eq!(packet.samples.last(), Some(&111.0));
        assert!(!clip_packet(&mut packet, Duration::from_millis(108), None));
    }

    #[test]
    fn failed_native_open_preserves_the_current_track_and_source() {
        let library = tempfile::tempdir().unwrap();
        let writer = SessionWriter::new(library.path(), true, Vec::new()).unwrap();
        let clock = Instant::now();
        let (control, _) = mpsc::channel();
        let mut meeting = MeetingCapture::start(
            RemoteAudio::default(),
            false,
            String::new(),
            &writer,
            clock,
            control,
            Arc::default(),
        )
        .unwrap();
        meeting.current.target = RemoteTarget::System;
        let previous = meeting.current.clone();
        let (send_frames, frames) = mpsc::sync_channel(1);
        let (commands, requests) = mpsc::channel();
        send_frames
            .send(CaptureEvent::Packet(CapturePacket {
                source: AudioSource::System,
                elapsed: Duration::from_millis(10),
                sample_rate: 16_000,
                samples: vec![0.4; 160],
            }))
            .unwrap();
        let worker = thread::spawn(move || {
            let _ = requests.recv();
            drop(send_frames);
        });
        meeting.native = Some(NativeInput {
            commands,
            worker,
            frames,
            offset: Duration::ZERO,
            from: Duration::ZERO,
        });
        let state = Mutex::new(Progress::new(previous.clone(), false, true));
        let (ack, result) = mpsc::channel();
        assert!(
            meeting
                .request(
                    RemoteAudio {
                        target: RemoteTarget::Process(0),
                        app: Some("Missing app".into()),
                        ..RemoteAudio::default()
                    },
                    false,
                    clock,
                    &state,
                    ack
                )
                .is_none()
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        let failure = loop {
            assert!(meeting.poll().is_none());
            if let Ok(result) = result.recv_timeout(Duration::from_millis(10)) {
                break result.unwrap_err();
            }
            assert!(Instant::now() < deadline, "activation did not complete");
        };
        assert_eq!(failure.kind(), io::ErrorKind::NotFound);
        assert_eq!(meeting.current, previous);
        assert_eq!(state.lock().unwrap().remote, previous);
        assert!(
            matches!(meeting.native.as_ref().and_then(NativeInput::read),
                         Some(CaptureEvent::Packet(packet)) if packet.samples == vec![0.4; 160])
        );
    }

    #[test]
    fn paused_selection_becomes_actual_only_on_resume() {
        let library = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(library.path(), true, Vec::new()).unwrap();
        let clock = Instant::now();
        let (control, _) = mpsc::channel();
        let mut meeting = MeetingCapture::start(
            RemoteAudio::default(),
            false,
            String::new(),
            &writer,
            clock,
            control,
            Arc::default(),
        )
        .unwrap();
        meeting.current.target = RemoteTarget::System;
        let previous = meeting.current.clone();
        let state = Mutex::new(Progress::new(previous.clone(), false, true));
        let (ack, result) = mpsc::channel();
        assert!(
            meeting
                .request(RemoteAudio::default(), true, clock, &state, ack)
                .is_none()
        );
        assert_eq!(result.recv().unwrap().unwrap(), RemoteChange::OnResume);
        assert_eq!(state.lock().unwrap().remote, previous);
        assert_eq!(
            state.lock().unwrap().remote_on_resume,
            Some(RemoteAudio::default())
        );
        assert!(meeting.native.is_none());
        let native = meeting.open_on_resume(clock).unwrap();
        meeting.resume(native, &mut writer, clock, &state).unwrap();
        assert_eq!(state.lock().unwrap().remote, RemoteAudio::default());
        assert!(state.lock().unwrap().remote_on_resume.is_none());
    }
}
