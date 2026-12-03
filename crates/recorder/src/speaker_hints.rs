use localscribe_capture::{TeamsWindow, teams_speaker_name};
use localscribe_notebook::speaker_hints::{self, SpeakerHint};
use std::{
    io,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::Duration,
};

const LIFETIME_MS: u64 = 3_000;
const MAX_SAVED_HINTS: usize = 4_000;
const NATIVE_INTERVAL: Duration = Duration::from_millis(750);
const MAX_NATIVE_AGE: Duration = Duration::from_secs(2);
static SAMPLING_TEAMS: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NativeCueProblem {
    AccessibilityPermission,
    WindowUnavailable,
}

#[derive(Default)]
pub(crate) struct NativeSampler {
    target: Option<TeamsWindow>,
    pending: Option<NativeSample>,
    next: Duration,
    pub(crate) problem: Option<NativeCueProblem>,
}

struct NativeSample {
    requested_at: Duration,
    result: Receiver<io::Result<Option<String>>>,
}

struct SamplingTeams;

impl Drop for SamplingTeams {
    fn drop(&mut self) {
        SAMPLING_TEAMS.store(false, Ordering::Release);
    }
}

impl NativeSampler {
    pub(crate) fn select(&mut self, target: Option<TeamsWindow>, now: Duration) {
        self.target = target;
        self.invalidate(now);
    }

    pub(crate) fn invalidate(&mut self, now: Duration) {
        self.pending = None;
        self.next = now;
        self.problem = None;
    }

    pub(crate) fn poll(&mut self, now: Duration, hints: &mut Timeline) {
        let Some(target) = self.target.as_ref() else {
            return;
        };
        if let Some(sample) = &self.pending {
            let result = match sample.result.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Disconnected) => Err(io::Error::other("Teams observation ended")),
                Err(TryRecvError::Empty) => return,
            };
            let at = sample.requested_at;
            self.pending = None;
            match result {
                Ok(name) => {
                    self.problem = None;
                    let at_ms = at.as_millis() as u64;
                    match name {
                        Some(name) if now.saturating_sub(at) <= MAX_NATIVE_AGE => hints.observe(
                            Channel::Teams,
                            SpeakerHint {
                                name,
                                source: "Teams visible label".into(),
                                process_id: target.process_id(),
                                window_handle: target.id() as i64,
                                start_ms: at_ms,
                                end_ms: at_ms,
                            },
                        ),
                        _ => hints.clear_channel(Channel::Teams, at_ms),
                    }
                }
                Err(error) => {
                    self.problem = Some(if error.kind() == io::ErrorKind::PermissionDenied {
                        NativeCueProblem::AccessibilityPermission
                    } else {
                        NativeCueProblem::WindowUnavailable
                    });
                    hints.clear_channel(Channel::Teams, now.as_millis() as u64);
                    self.next = now.saturating_add(Duration::from_secs(3));
                }
            }
        }
        if now < self.next
            || SAMPLING_TEAMS
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return;
        }
        let lease = SamplingTeams;
        let target = target.clone();
        let (sender, result) = mpsc::sync_channel(1);
        // A meeting accessibility provider can stall. It must not block capture, a pause,
        // choosing another window, or closing a recording. Permit one request process-wide.
        if thread::Builder::new()
            .name("localscribe-teams-speaker".into())
            .spawn(move || {
                let _lease = lease;
                let _ = sender.send(teams_speaker_name(&target));
            })
            .is_ok()
        {
            self.pending = Some(NativeSample {
                requested_at: now,
                result,
            });
        }
        self.next = now.saturating_add(NATIVE_INTERVAL);
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Channel {
    Browser,
    Teams,
}

#[derive(Default)]
pub(crate) struct Timeline {
    browser: Option<SpeakerHint>,
    teams: Option<SpeakerHint>,
    remembered: Option<SpeakerHint>,
    recorded: Vec<SpeakerHint>,
}

impl Timeline {
    pub(crate) fn observe(&mut self, channel: Channel, observation: SpeakerHint) {
        let at = observation.start_ms;
        if let Some(active) = self.active_mut(channel).as_mut() {
            if at < active.end_ms {
                return;
            }
            if at.saturating_sub(active.end_ms) < LIFETIME_MS
                && observation.name == active.name
                && observation.source == active.source
                && observation.process_id == active.process_id
                && observation.window_handle == active.window_handle
            {
                active.end_ms = at;
                return;
            }
        }
        self.clear_channel(channel, at);
        *self.active_mut(channel) = Some(observation);
    }

    pub(crate) fn expire(&mut self, now: u64) {
        for channel in [Channel::Browser, Channel::Teams] {
            if self
                .active_mut(channel)
                .as_ref()
                .is_some_and(|active| now.saturating_sub(active.end_ms) >= LIFETIME_MS)
            {
                self.clear_channel(channel, now);
            }
        }
        if self
            .remembered
            .as_ref()
            .is_some_and(|hint| now.saturating_sub(hint.end_ms) >= LIFETIME_MS)
        {
            self.clear_remembered();
        }
    }

    pub(crate) fn current(&self) -> Option<&str> {
        if let Some(voice) = &self.remembered {
            return Some(voice.name.as_str());
        }
        let mut names = [&self.browser, &self.teams]
            .into_iter()
            .filter_map(|hint| hint.as_ref().map(|hint| hint.name.as_str()));
        let first = names.next()?;
        names.all(|name| first == name).then_some(first)
    }

    pub(crate) fn observe_remembered(&mut self, hint: SpeakerHint, now: u64) {
        if hint.end_ms <= hint.start_ms {
            return;
        }
        if now.saturating_sub(hint.end_ms) < LIFETIME_MS
            && self
                .remembered
                .as_ref()
                .is_none_or(|current| current.end_ms <= hint.end_ms)
        {
            self.remembered = Some(hint.clone());
        }
        if self.recorded.len() < MAX_SAVED_HINTS {
            self.recorded.push(hint);
        }
    }

    pub(crate) fn clear_remembered(&mut self) {
        self.remembered = None;
    }

    pub(crate) fn clear_browser_observation(&mut self, boundary: u64) {
        if self
            .browser
            .as_ref()
            .is_some_and(|active| boundary >= active.end_ms)
        {
            self.clear_channel(Channel::Browser, boundary);
        }
    }

    pub(crate) fn clear_channel(&mut self, channel: Channel, boundary: u64) {
        let Some(mut hint) = self.active_mut(channel).take() else {
            return;
        };
        hint.end_ms = boundary.min(hint.end_ms.saturating_add(LIFETIME_MS));
        if hint.end_ms > hint.start_ms && self.recorded.len() < MAX_SAVED_HINTS {
            self.recorded.push(hint);
        }
    }

    pub(crate) fn clear(&mut self, boundary: u64) {
        self.clear_channel(Channel::Browser, boundary);
        self.clear_channel(Channel::Teams, boundary);
        self.clear_remembered();
    }

    pub(crate) fn save(&mut self, stage: &Path) -> io::Result<()> {
        if self.recorded.is_empty() {
            return Ok(());
        }
        self.recorded.sort_by_key(|hint| hint.start_ms);
        speaker_hints::save(stage, &self.recorded)
    }

    fn active_mut(&mut self, channel: Channel) -> &mut Option<SpeakerHint> {
        match channel {
            Channel::Browser => &mut self.browser,
            Channel::Teams => &mut self.teams,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation(name: &str, at: u64) -> SpeakerHint {
        SpeakerHint {
            name: name.into(),
            source: "Selected meeting".into(),
            process_id: 0,
            window_handle: 0,
            start_ms: at,
            end_ms: at,
        }
    }

    #[test]
    fn live_remembered_voice_precedes_shared_endpoint_until_it_expires() {
        let mut hints = Timeline::default();
        hints.observe(Channel::Teams, observation("Orion Room", 1000));
        let remembered = SpeakerHint {
            source: "Remembered voice suggestion".into(),
            end_ms: 1300,
            ..observation("Amal", 1000)
        };
        hints.observe_remembered(remembered, 1400);
        assert_eq!(hints.current(), Some("Amal"));
        hints.clear_remembered();
        assert_eq!(hints.current(), Some("Orion Room"));
    }

    #[test]
    fn speaker_observations_expire_and_do_not_bridge_a_pause() {
        let stage = tempfile::tempdir().unwrap();
        let mut hints = Timeline::default();
        hints.observe(Channel::Browser, observation("Marie", 1_000));
        hints.observe(Channel::Browser, observation("Marie", 1_700));
        hints.clear(2_000);
        assert_eq!(hints.current(), None);
        hints.observe(Channel::Browser, observation("Marie", 10_000));
        hints.expire(14_000);
        assert_eq!(hints.current(), None);
        hints.save(stage.path()).unwrap();

        let saved = speaker_hints::load(stage.path()).unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!((saved[0].start_ms, saved[0].end_ms), (1_000, 2_000));
        assert_eq!((saved[1].start_ms, saved[1].end_ms), (10_000, 13_000));
        assert_eq!(speaker_hints::match_ranges([(4_000, 9_000)], &saved), None);
    }

    #[test]
    fn browser_clear_ends_only_a_current_non_stale_observation() {
        let mut hints = Timeline::default();
        hints.observe(Channel::Browser, observation("Marie", 1000));
        hints.observe(Channel::Browser, observation("Marie", 1700));
        hints.observe(Channel::Teams, observation("Marie", 1600));
        hints.clear_browser_observation(1200);
        assert!(hints.browser.is_some());
        hints.clear_browser_observation(1800);
        assert!(hints.browser.is_none());
        assert_eq!(hints.current(), Some("Marie"));
        assert_eq!(hints.recorded[0].end_ms, 1800);
    }

    #[test]
    fn competing_sources_are_provisional_and_stale_observations_are_ignored() {
        let mut hints = Timeline::default();
        hints.observe(Channel::Browser, observation("Marie", 1_000));
        hints.observe(Channel::Teams, observation("Ali", 1_050));
        assert_eq!(hints.current(), None);
        hints.observe(Channel::Teams, observation("Marie", 1_000));
        assert_eq!(hints.current(), None);
        hints.clear_channel(Channel::Teams, 1_100);
        assert_eq!(hints.current(), Some("Marie"));
    }
}
