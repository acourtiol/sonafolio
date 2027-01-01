use crate::{
    Control, RemoteChange, RemoteTarget,
    speaker_hints::{Channel, Timeline},
    store::SessionWriter,
};
pub(crate) use sonafolio_browser_bridge::generate_pairing_code as pairing_code;
use sonafolio_browser_bridge::{
    Bridge, BridgeOptions, BrowserEvent, BrowserEventKind, SessionSnapshot,
};
use sonafolio_capture::{AudioSource, CapturePacket};
use sonafolio_notebook::speaker_hints::SpeakerHint;
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant},
};

const RATE: u32 = 16_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BrowserAudioHealthEvent {
    Started(u64),
    Ended(u64),
    Frame { at_ms: u64, peak: f32 },
}

pub(crate) struct BrowserSession {
    bridge: Bridge,
    paused: Arc<AtomicBool>,
    events: Receiver<BrowserEvent>,
    audio_anchor: Option<Duration>,
    audio_from: Duration,
    audio_ended_once: bool,
}

impl BrowserSession {
    pub(crate) fn start(
        writer: &SessionWriter,
        clock: Instant,
        target: RemoteTarget,
        code: String,
        commands: Sender<Control>,
        pairing_approval: Arc<sonafolio_browser_bridge::PairingApproval>,
    ) -> io::Result<Self> {
        let session_id = writer.session_id().to_owned();
        let session_directory = writer.stage.clone();
        let paused = Arc::new(AtomicBool::new(false));
        let is_paused = Arc::clone(&paused);
        let authorize_paused = Arc::clone(&paused);
        let (sender, events) = mpsc::sync_channel(64);
        let mut bridge = Bridge::new(BridgeOptions {
            pairing_code: code,
            pairing_approval,
            allow_tab_audio: Arc::new(AtomicBool::new(target == RemoteTarget::Browser)),
            current_session: Arc::new(move || {
                Some(SessionSnapshot {
                    session_id: session_id.clone(),
                    session_directory: session_directory.clone(),
                    elapsed_ms: clock.elapsed().as_millis().min(i64::MAX as u128) as i64,
                    paused: is_paused.load(Ordering::Acquire),
                })
            }),
            on_event: Arc::new(move |event| {
                sender.try_send(event).map_err(|error| error.to_string())
            }),
            request_tab_audio: Some(Arc::new(move |session| {
                let expires_at = Instant::now() + Duration::from_secs(3);
                let (ack, reply) = mpsc::channel();
                commands
                    .send(Control::BrowserTabAudio {
                        session_id: session.to_owned(),
                        expires_at,
                        ack,
                    })
                    .map_err(|_| "audio-switch-failed")?;
                while !authorize_paused.load(Ordering::Acquire) && Instant::now() < expires_at {
                    match reply.recv_timeout(Duration::from_millis(50)) {
                        Ok(Ok(RemoteChange::Applied)) => return Ok(()),
                        Err(RecvTimeoutError::Timeout) => continue,
                        _ => break,
                    }
                }
                Err("audio-switch-failed")
            })),
        })?;
        bridge.start()?;
        Ok(Self {
            bridge,
            paused,
            events,
            audio_anchor: None,
            audio_from: Duration::ZERO,
            audio_ended_once: false,
        })
    }

    pub(crate) fn set_tab_audio(&mut self, enabled: bool, at: Duration) {
        if enabled {
            self.audio_from = at;
        }
        self.bridge.set_tab_audio(enabled);
    }

    pub(crate) fn revoke(&mut self) {
        self.bridge.invalidate_binding();
    }

    pub(crate) fn set_paused(&mut self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if paused {
            self.bridge.invalidate_binding();
        }
    }

    pub(crate) fn drain(
        &mut self,
        writer: &mut SessionWriter,
        speaker_hints: &mut Timeline,
    ) -> io::Result<Vec<BrowserAudioHealthEvent>> {
        self.drain_through(writer, speaker_hints, None)
    }

    pub(crate) fn drain_through(
        &mut self,
        writer: &mut SessionWriter,
        speaker_hints: &mut Timeline,
        until: Option<Duration>,
    ) -> io::Result<Vec<BrowserAudioHealthEvent>> {
        let mut health_events = Vec::new();
        for event in self.events.try_iter() {
            let at = Duration::from_millis(event.elapsed_ms.max(0) as u64);
            match event.kind {
                BrowserEventKind::AudioStarted => {
                    self.audio_anchor = None;
                    let marker = if self.audio_ended_once {
                        "Chrome meeting audio resumed after a gap."
                    } else {
                        "Chrome meeting audio connected."
                    };
                    self.audio_ended_once = false;
                    health_events.push(BrowserAudioHealthEvent::Started(
                        event.elapsed_ms.max(0) as u64
                    ));
                    writer.marker(at, marker);
                }
                BrowserEventKind::AudioEnded => {
                    self.audio_anchor = None;
                    self.audio_ended_once = true;
                    health_events.push(BrowserAudioHealthEvent::Ended(
                        event.elapsed_ms.max(0) as u64
                    ));
                    writer.marker(at, "Gap in Chrome meeting audio began.");
                }
                BrowserEventKind::Audio {
                    sample_offset,
                    pcm_s16le,
                    ..
                } => {
                    let samples: Vec<_> = pcm_s16le
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&pair| f32::from(i16::from_le_bytes(pair)) / 32768.0)
                        .collect();
                    let anchor = *self.audio_anchor.get_or_insert_with(|| {
                        at.saturating_sub(samples_duration(samples.len() as u64))
                    });
                    let mut packet = CapturePacket {
                        source: AudioSource::System,
                        elapsed: anchor.saturating_add(samples_duration(sample_offset)),
                        sample_rate: RATE,
                        samples,
                    };
                    if !crate::remote::clip_packet(&mut packet, self.audio_from, until) {
                        continue;
                    }
                    let frame_at = packet.elapsed + samples_duration(packet.samples.len() as u64);
                    let peak = packet
                        .samples
                        .iter()
                        .filter(|sample| sample.is_finite())
                        .map(|sample| sample.abs())
                        .fold(0.0_f32, f32::max);
                    health_events.push(BrowserAudioHealthEvent::Frame {
                        at_ms: frame_at.as_millis().min(u128::from(u64::MAX)) as u64,
                        peak,
                    });
                    writer.append(packet, Duration::ZERO)?;
                }
                BrowserEventKind::Slide {
                    path,
                    sha256,
                    pinned,
                    ..
                } => {
                    writer.add_slide(&path, at, &event.provider, &sha256, pinned)?;
                }
                BrowserEventKind::Hint { text } => writer.marker(at, text),
                BrowserEventKind::Speaker { name } if event.session_id == writer.session_id() => {
                    let at = at.as_millis() as u64;
                    speaker_hints.observe(
                        Channel::Browser,
                        SpeakerHint {
                            name,
                            source: format!("Browser · {}", event.provider),
                            process_id: 0,
                            window_handle: 0,
                            start_ms: at,
                            end_ms: at,
                        },
                    );
                }
                BrowserEventKind::SpeakerClear if event.session_id == writer.session_id() => {
                    speaker_hints.clear_browser_observation(at.as_millis() as u64);
                }
                BrowserEventKind::Speaker { .. } | BrowserEventKind::SpeakerClear => {}
            }
        }
        Ok(health_events)
    }
}

fn samples_duration(samples: u64) -> Duration {
    Duration::from_secs(samples / u64::from(RATE))
        + Duration::from_nanos(samples % u64::from(RATE) * 1_000_000_000 / u64::from(RATE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hound::WavReader;

    fn isolated_session() -> (BrowserSession, mpsc::SyncSender<BrowserEvent>) {
        let (sender, events) = mpsc::sync_channel(8);
        let session = BrowserSession {
            bridge: Bridge::new(BridgeOptions {
                pairing_code: pairing_code(),
                pairing_approval: Arc::default(),
                allow_tab_audio: Arc::new(AtomicBool::new(true)),
                current_session: Arc::new(|| None),
                on_event: Arc::new(|_| Ok(())),
                request_tab_audio: None,
            })
            .unwrap(),
            paused: Arc::new(AtomicBool::new(false)),
            events,
            audio_anchor: None,
            audio_from: Duration::ZERO,
            audio_ended_once: false,
        };
        (session, sender)
    }

    #[test]
    fn ambiguous_browser_speaker_ends_at_observation_boundary_in_finished_notebook() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(root.path(), true, Vec::new()).unwrap();
        let id = writer.session_id().to_owned();
        let (mut session, sender) = isolated_session();
        for (elapsed_ms, session_id, kind) in [
            (
                100,
                &id[..],
                BrowserEventKind::Speaker {
                    name: "Amal".into(),
                },
            ),
            (450, "previous-meeting", BrowserEventKind::SpeakerClear),
            (
                700,
                &id[..],
                BrowserEventKind::Speaker {
                    name: "Amal".into(),
                },
            ),
            (1200, &id[..], BrowserEventKind::SpeakerClear),
            (
                1350,
                "previous-meeting",
                BrowserEventKind::Speaker {
                    name: "Clara".into(),
                },
            ),
        ] {
            sender
                .send(BrowserEvent {
                    session_id: session_id.into(),
                    elapsed_ms,
                    provider: "Google Meet".into(),
                    kind,
                })
                .unwrap();
        }
        let mut timeline = Timeline::default();
        session.drain(&mut writer, &mut timeline).unwrap();
        timeline.clear(6000);
        timeline.save(&writer.stage).unwrap();
        let recording = writer
            .finish(Duration::from_secs(6), None, &AtomicBool::new(false), || {})
            .unwrap();
        let hints = sonafolio_notebook::speaker_hints::load(&recording.path).unwrap();
        assert_eq!(hints.len(), 1);
        assert_eq!(
            (hints[0].name.as_str(), hints[0].start_ms, hints[0].end_ms),
            ("Amal", 100, 1200)
        );
    }

    #[test]
    fn paired_pcm_lands_on_the_remote_track() {
        let root = tempfile::tempdir().unwrap();
        let mut writer = SessionWriter::new(root.path(), true, Vec::new()).unwrap();
        writer.set_remote(RemoteTarget::Browser, None, false);
        let (mut session, sender) = isolated_session();
        let mut event = BrowserEvent {
            session_id: writer.session_id().to_owned(),
            elapsed_ms: 100,
            provider: "Google Meet".into(),
            kind: BrowserEventKind::AudioStarted,
        };
        sender.send(event.clone()).unwrap();
        event.kind = BrowserEventKind::Audio {
            sequence: 0,
            sample_offset: 0,
            capture_age_ms: 0,
            pcm_s16le: [0, 0x40].repeat(800),
        };
        sender.send(event.clone()).unwrap();
        event.elapsed_ms = 120;
        event.kind = BrowserEventKind::AudioEnded;
        sender.send(event.clone()).unwrap();
        event.elapsed_ms = 130;
        event.kind = BrowserEventKind::AudioStarted;
        sender.send(event).unwrap();
        let health = session
            .drain(&mut writer, &mut Timeline::default())
            .unwrap();
        assert!(matches!(health[0], BrowserAudioHealthEvent::Started(100)));
        assert!(matches!(health[1], BrowserAudioHealthEvent::Frame { peak, .. } if peak > 0.4));
        assert!(matches!(health[2], BrowserAudioHealthEvent::Ended(120)));
        assert!(matches!(health[3], BrowserAudioHealthEvent::Started(130)));
        let finished = writer
            .finish(
                Duration::from_millis(150),
                None,
                &AtomicBool::new(false),
                || {},
            )
            .unwrap();
        let read = |file: &str| {
            WavReader::open(finished.path.join(file))
                .unwrap()
                .into_samples::<i16>()
                .map(Result::unwrap)
                .collect::<Vec<_>>()
        };
        let local = read("local.wav");
        let remote = read("remote.wav");
        assert_eq!(local, vec![0; 2400]);
        assert!(remote[..800].iter().all(|sample| *sample == 0));
        assert!(remote[800..1600].iter().all(|sample| *sample > 16_000));
        assert!(remote[1600..].iter().all(|sample| *sample == 0));
        let transcript = std::fs::read_to_string(finished.path.join("transcript.jsonl")).unwrap();
        assert!(transcript.contains("Gap in Chrome meeting audio began."));
        assert!(transcript.contains("Chrome meeting audio resumed after a gap."));
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(finished.path.join("session.json")).unwrap())
                .unwrap();
        assert_eq!(record["app"], "Browser");
        assert_eq!(record["devices"]["remote"]["mode"], "browserTab");
    }
}
