//! Per-leg capture liveness and sustained-silence state.

const FRAME_STALL_GRACE_MS: u64 = 8_000;
const SILENCE_GRACE_MS: u64 = 15_000;
const START_LEVEL_WINDOW_MS: u64 = 1_000;
const START_SIGNAL_FLOOR: f32 = 0.0001;
const MAX_RESTARTS_PER_LEG: u8 = 3;
pub(crate) const SIGNAL_FLOOR: f32 = 0.001;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptureLeg {
    Microphone,
    Meeting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HealthEvent {
    Stalled {
        leg: CaptureLeg,
        restart: bool,
        terminal: bool,
        attempt: u8,
    },
    Recovered(CaptureLeg),
    Silent(CaptureLeg),
    SoundResumed(CaptureLeg),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CaptureHealthSnapshot {
    pub microphone_stalled: bool,
    pub meeting_stalled: bool,
    pub microphone_silent: bool,
    pub meeting_silent: bool,
    pub microphone_near_zero: bool,
    pub meeting_near_zero: bool,
}

#[derive(Clone, Copy, Debug, Default)]
enum StartLevel {
    #[default]
    Waiting,
    Listening(u64),
    NearZero,
    HeardAudio,
}

impl StartLevel {
    fn on_frame(self, at_ms: u64, peak: f32) -> Self {
        if peak.is_finite() && peak >= START_SIGNAL_FLOOR {
            return Self::HeardAudio;
        }
        match self {
            Self::Waiting => Self::Listening(at_ms),
            Self::Listening(first) if at_ms.saturating_sub(first) >= START_LEVEL_WINDOW_MS => {
                Self::NearZero
            }
            _ => self,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct LegState {
    enabled: bool,
    restartable: bool,
    last_frame_ms: u64,
    stalled: bool,
    last_restart_ms: u64,
    last_signal_ms: u64,
    silent: bool,
    restarts: u8,
    abandoned: bool,
    start_level: StartLevel,
}

impl LegState {
    fn new(enabled: bool, restartable: bool, now_ms: u64) -> Self {
        Self {
            enabled,
            restartable,
            last_frame_ms: now_ms,
            stalled: false,
            last_restart_ms: now_ms,
            last_signal_ms: now_ms,
            silent: false,
            restarts: 0,
            abandoned: false,
            start_level: StartLevel::Waiting,
        }
    }

    fn reset(&mut self, now_ms: u64) -> bool {
        let recovered = self.stalled;
        self.last_frame_ms = now_ms;
        self.stalled = false;
        self.last_signal_ms = now_ms;
        self.silent = false;
        self.restarts = 0;
        self.abandoned = false;
        self.start_level = StartLevel::Waiting;
        recovered
    }
}

/// Stateful health monitors. Poll from the recorder worker, never from an audio callback.
pub(crate) struct CaptureHealth {
    microphone: LegState,
    meeting: LegState,
}

impl CaptureHealth {
    pub(crate) fn new(
        now_ms: u64,
        microphone_enabled: bool,
        meeting_enabled: bool,
        meeting_restartable: bool,
    ) -> Self {
        Self {
            microphone: LegState::new(microphone_enabled, true, now_ms),
            meeting: LegState::new(meeting_enabled, meeting_restartable, now_ms),
        }
    }

    pub(crate) fn snapshot(&self) -> CaptureHealthSnapshot {
        CaptureHealthSnapshot {
            microphone_stalled: self.microphone.enabled && self.microphone.stalled,
            meeting_stalled: self.meeting.enabled && self.meeting.stalled,
            microphone_silent: self.microphone.enabled && self.microphone.silent,
            meeting_silent: self.meeting.enabled && self.meeting.silent,
            microphone_near_zero: self.microphone.enabled
                && matches!(self.microphone.start_level, StartLevel::NearZero),
            meeting_near_zero: self.meeting.enabled
                && matches!(self.meeting.start_level, StartLevel::NearZero),
        }
    }

    pub(crate) fn enable(&mut self, leg: CaptureLeg, now_ms: u64) {
        let state = self.state_mut(leg);
        state.enabled = true;
        state.reset(now_ms);
    }

    /// Intentional pause/mute disables the watchdog without generating a recovery warning.
    pub(crate) fn disable(&mut self, leg: CaptureLeg, now_ms: u64) {
        let state = self.state_mut(leg);
        state.enabled = false;
        state.reset(now_ms);
    }

    /// A native source starts watching for frames immediately. A browser starts once paired.
    pub(crate) fn configure_meeting_source(&mut self, native: bool, now_ms: u64) {
        self.meeting = LegState::new(native, native, now_ms);
    }

    pub(crate) fn on_frame(&mut self, leg: CaptureLeg, at_ms: u64, peak: f32) -> Vec<HealthEvent> {
        let state = self.state_mut(leg);
        if !state.enabled {
            return Vec::new();
        }
        // A packet queued before a restart must not make the restarted source look healthy.
        if state.stalled && at_ms < state.last_restart_ms {
            return Vec::new();
        }
        let mut events = Vec::with_capacity(2);
        state.last_frame_ms = at_ms;
        if state.stalled {
            state.stalled = false;
            state.start_level = StartLevel::Waiting;
            events.push(HealthEvent::Recovered(leg));
        }
        state.start_level = state.start_level.on_frame(at_ms, peak);
        if peak.is_finite() && peak >= SIGNAL_FLOOR {
            // A healthy audio frame starts a fresh restart budget. A stream that
            // only emits silence still needs the bounded retry protection.
            state.restarts = 0;
            state.abandoned = false;
            state.last_signal_ms = at_ms;
            if state.silent {
                state.silent = false;
                events.push(HealthEvent::SoundResumed(leg));
            }
        } else if !state.silent && at_ms.saturating_sub(state.last_signal_ms) > SILENCE_GRACE_MS {
            state.silent = true;
            events.push(HealthEvent::Silent(leg));
        }
        events
    }

    pub(crate) fn poll(&mut self, now_ms: u64) -> Vec<HealthEvent> {
        [CaptureLeg::Microphone, CaptureLeg::Meeting]
            .into_iter()
            .filter_map(|leg| {
                let state = self.state_mut(leg);
                if !state.enabled || state.abandoned {
                    return None;
                }
                if state.stalled && !state.restartable {
                    return None;
                }
                let elapsed = if state.stalled {
                    now_ms.saturating_sub(state.last_restart_ms)
                } else {
                    now_ms.saturating_sub(state.last_frame_ms)
                };
                if elapsed <= FRAME_STALL_GRACE_MS {
                    return None;
                }
                state.stalled = true;
                if state.abandoned {
                    return None;
                }
                if !state.restartable {
                    return Some(HealthEvent::Stalled {
                        leg,
                        restart: false,
                        terminal: false,
                        attempt: 0,
                    });
                }
                if state.restarts < MAX_RESTARTS_PER_LEG {
                    state.restarts += 1;
                    state.last_restart_ms = now_ms;
                    Some(HealthEvent::Stalled {
                        leg,
                        restart: true,
                        terminal: false,
                        attempt: state.restarts,
                    })
                } else {
                    state.abandoned = true;
                    Some(HealthEvent::Stalled {
                        leg,
                        restart: false,
                        terminal: true,
                        attempt: state.restarts,
                    })
                }
            })
            .collect()
    }

    fn state_mut(&mut self, leg: CaptureLeg) -> &mut LegState {
        match leg {
            CaptureLeg::Microphone => &mut self.microphone,
            CaptureLeg::Meeting => &mut self.meeting,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_level_check_uses_real_packets_and_clears_after_signal() {
        let mut health = CaptureHealth::new(0, true, true, true);
        assert!(health.poll(4_000).is_empty());
        assert!(!health.snapshot().microphone_near_zero);
        health.on_frame(CaptureLeg::Microphone, 4_000, 0.0);
        health.on_frame(CaptureLeg::Meeting, 4_000, 0.0002);
        health.on_frame(CaptureLeg::Microphone, 4_999, 0.0);
        assert!(!health.snapshot().microphone_near_zero);
        health.on_frame(CaptureLeg::Microphone, 5_000, 0.0);
        health.on_frame(CaptureLeg::Meeting, 5_000, 0.0);
        let snapshot = health.snapshot();
        assert!(snapshot.microphone_near_zero);
        assert!(!snapshot.microphone_silent && !snapshot.meeting_near_zero);

        health.on_frame(CaptureLeg::Microphone, 5_020, 0.001);
        health.on_frame(CaptureLeg::Microphone, 6_050, 0.0);
        assert!(!health.snapshot().microphone_near_zero);
        health.configure_meeting_source(true, 7_000);
        health.on_frame(CaptureLeg::Meeting, 7_100, 0.0);
        health.on_frame(CaptureLeg::Meeting, 8_100, 0.0);
        assert!(health.snapshot().meeting_near_zero);
        health.disable(CaptureLeg::Meeting, 8_200);
        assert!(!health.snapshot().meeting_near_zero);
    }

    #[test]
    fn stall_grace_is_strict_and_retries_only_after_another_grace_period() {
        let mut health = CaptureHealth::new(0, true, false, false);
        assert!(health.poll(FRAME_STALL_GRACE_MS).is_empty());
        assert_eq!(
            health.poll(FRAME_STALL_GRACE_MS + 1),
            [HealthEvent::Stalled {
                leg: CaptureLeg::Microphone,
                restart: true,
                terminal: false,
                attempt: 1,
            }]
        );
        assert_eq!(
            health.poll(FRAME_STALL_GRACE_MS * 2 + 2),
            [HealthEvent::Stalled {
                leg: CaptureLeg::Microphone,
                restart: true,
                terminal: false,
                attempt: 2,
            }]
        );
        assert_eq!(
            health.on_frame(CaptureLeg::Microphone, 20_000, 0.1),
            [HealthEvent::Recovered(CaptureLeg::Microphone)]
        );
    }

    #[test]
    fn intentional_mute_and_pause_resets_ignore_missing_frames() {
        let mut health = CaptureHealth::new(0, true, true, true);
        health.disable(CaptureLeg::Microphone, 2_000);
        health.disable(CaptureLeg::Meeting, 2_000);
        assert!(health.poll(100_000).is_empty());
        health.enable(CaptureLeg::Microphone, 100_000);
        assert!(health.poll(100_000 + FRAME_STALL_GRACE_MS).is_empty());
    }

    #[test]
    fn unpaired_browser_source_is_not_monitored_until_audio_begins() {
        let mut health = CaptureHealth::new(0, false, false, false);
        assert!(health.poll(60_000).is_empty());
        health.enable(CaptureLeg::Meeting, 60_000);
        assert!(health.poll(60_000 + FRAME_STALL_GRACE_MS).is_empty());
        assert!(matches!(
            health.poll(60_000 + FRAME_STALL_GRACE_MS + 1).first(),
            Some(HealthEvent::Stalled {
                leg: CaptureLeg::Meeting,
                restart: false,
                ..
            })
        ));
    }

    #[test]
    fn sustained_silence_warns_once_and_clears_on_audio() {
        let mut health = CaptureHealth::new(0, true, false, false);
        assert!(
            health
                .on_frame(CaptureLeg::Microphone, SILENCE_GRACE_MS, 0.0)
                .is_empty()
        );
        assert_eq!(
            health.on_frame(CaptureLeg::Microphone, SILENCE_GRACE_MS + 1, 0.0),
            [HealthEvent::Silent(CaptureLeg::Microphone)]
        );
        assert!(
            health
                .on_frame(CaptureLeg::Microphone, SILENCE_GRACE_MS + 2, 0.0)
                .is_empty()
        );
        assert_eq!(
            health.on_frame(CaptureLeg::Microphone, SILENCE_GRACE_MS + 3, 0.1),
            [HealthEvent::SoundResumed(CaptureLeg::Microphone)]
        );
        assert!(!health.snapshot().microphone_silent);
    }

    #[test]
    fn restart_budget_is_bounded_and_terminal_state_does_not_repeat() {
        let mut health = CaptureHealth::new(0, true, false, false);
        let period = FRAME_STALL_GRACE_MS + 2;
        for attempt in 1..=MAX_RESTARTS_PER_LEG {
            let now = u64::from(attempt) * period;
            let event = health.poll(now);
            assert_eq!(event.len(), 1);
            assert!(matches!(
                event[0],
                HealthEvent::Stalled { restart: true, .. }
            ));
            health.on_frame(CaptureLeg::Microphone, now + 1, 0.0);
        }
        let now = u64::from(MAX_RESTARTS_PER_LEG + 1) * period;
        assert!(matches!(
            health.poll(now)[0],
            HealthEvent::Stalled { terminal: true, .. }
        ));
        health.on_frame(CaptureLeg::Microphone, now + 1, 0.0);
        assert!(health.poll(now + FRAME_STALL_GRACE_MS + 2).is_empty());
    }

    #[test]
    fn healthy_audio_resets_restart_budget() {
        let mut health = CaptureHealth::new(0, true, false, false);
        let period = FRAME_STALL_GRACE_MS + 2;
        for attempt in 1..=MAX_RESTARTS_PER_LEG {
            let now = u64::from(attempt) * period;
            assert!(matches!(
                health.poll(now)[0],
                HealthEvent::Stalled { restart: true, .. }
            ));
            health.on_frame(CaptureLeg::Microphone, now + 1, 0.0);
        }
        health.on_frame(
            CaptureLeg::Microphone,
            u64::from(MAX_RESTARTS_PER_LEG) * period + 2,
            SIGNAL_FLOOR,
        );
        let next_stall = u64::from(MAX_RESTARTS_PER_LEG) * period + 2 + period;
        assert!(matches!(
            health.poll(next_stall)[0],
            HealthEvent::Stalled {
                restart: true,
                attempt: 1,
                ..
            }
        ));
    }

    #[test]
    fn queued_pre_restart_pcm_does_not_clear_stalled_state() {
        let mut health = CaptureHealth::new(0, true, false, false);
        health.poll(FRAME_STALL_GRACE_MS + 1);
        assert!(health.snapshot().microphone_stalled);
        assert!(
            health
                .on_frame(CaptureLeg::Microphone, FRAME_STALL_GRACE_MS, 0.2)
                .is_empty()
        );
        assert!(health.snapshot().microphone_stalled);
        assert_eq!(
            health.on_frame(CaptureLeg::Microphone, FRAME_STALL_GRACE_MS + 2, 0.2),
            [HealthEvent::Recovered(CaptureLeg::Microphone)]
        );
    }
}
