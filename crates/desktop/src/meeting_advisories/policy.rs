use localscribe_recorder::{MicrophoneActivity, ProcessChoice};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

const OFFER_COOLDOWN: Duration = Duration::from_secs(60);
const END_DEBOUNCE: Duration = Duration::from_secs(3);
const SNAPSHOT_MAX_AGE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Settings {
    pub enabled: bool,
    pub apps: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            apps: ["Microsoft Teams", "Zoom", "Webex"]
                .map(String::from)
                .into(),
        }
    }
}

impl Settings {
    pub fn add(&mut self, id: &str) -> bool {
        let id = id.trim();
        if id.is_empty()
            || id.len() > 255
            || id.contains(['/', '\\'])
            || id.chars().any(char::is_control)
        {
            return false;
        }
        let key = app_key(id);
        if key.is_empty() || self.apps.iter().any(|existing| app_key(existing) == key) {
            return false;
        }
        self.apps.push(id.into());
        true
    }
}

pub(crate) fn app_key(id: &str) -> String {
    let id = id.trim().to_ascii_lowercase();
    let name = id.strip_suffix(".exe").unwrap_or(&id);
    match name {
        "microsoft teams"
        | "teams"
        | "ms-teams"
        | "com.microsoft.teams"
        | "com.microsoft.teams2" => "teams".into(),
        "zoom" | "zoom.us" | "us.zoom.xos" => "zoom".into(),
        "webex"
        | "webex meetings"
        | "ciscocollabhost"
        | "cisco-systems.spark"
        | "com.cisco.webexmeetingsapp" => "webex".into(),
        _ => name.into(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DetectedApp {
    pub key: String,
    pub process: ProcessChoice,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Advisory {
    Review(DetectedApp),
    End,
}

#[derive(Default)]
struct Snapshot {
    apps: BTreeMap<String, u32>,
    pids: BTreeSet<u32>,
}

impl Snapshot {
    fn new(scanned: &[MicrophoneActivity], own_pid: u32) -> Self {
        let mut snapshot = Self::default();
        for item in scanned
            .iter()
            .filter(|item| item.pid != 0 && item.pid != own_pid)
        {
            snapshot.pids.insert(item.pid);
            for id in &item.app_ids {
                let key = app_key(id);
                if !key.is_empty() {
                    snapshot
                        .apps
                        .entry(key)
                        .and_modify(|pid| *pid = (*pid).min(item.pid))
                        .or_insert(item.pid);
                }
            }
        }
        snapshot
    }
}

#[derive(Default)]
pub(super) struct Policy {
    active: Snapshot,
    observed_at: Option<Instant>,
    offered: BTreeMap<String, Instant>,
    watch: Option<EndWatch>,
}

impl Policy {
    pub fn reset(&mut self) {
        self.active = Snapshot::default();
        self.observed_at = None;
        self.watch = None;
    }

    pub fn gap(&mut self) {
        if let Some(watch) = &mut self.watch {
            watch.quiet_since = None;
        }
    }

    fn has_recent_snapshot(&self, now: Instant) -> bool {
        self.observed_at
            .is_some_and(|at| now.duration_since(at) <= SNAPSHOT_MAX_AGE)
    }

    pub fn arm(&mut self, selected: Option<&ProcessChoice>, settings: &Settings, now: Instant) {
        self.watch = None;
        if !settings.enabled {
            return;
        }
        let recent = self.has_recent_snapshot(now);
        let mut groups = BTreeSet::new();
        let explicit_pid = selected.map(|process| {
            groups.insert(app_key(&process.name));
            process.pid
        });
        if explicit_pid.is_none() && recent {
            groups.extend(
                settings
                    .apps
                    .iter()
                    .map(|name| app_key(name))
                    .filter(|key| self.active.apps.contains_key(key)),
            );
        }
        if !groups.is_empty() || explicit_pid.is_some() {
            let mut watch = EndWatch {
                groups,
                explicit_pid,
                ..EndWatch::default()
            };
            watch.saw_activity = recent && watch.is_live(&self.active);
            self.watch = Some(watch);
        }
    }

    pub fn disarm(&mut self) {
        self.watch = None;
    }

    pub fn observe(
        &mut self,
        scanned: &[MicrophoneActivity],
        settings: &Settings,
        own_pid: u32,
        can_offer: bool,
        now: Instant,
    ) -> Option<Advisory> {
        if !settings.enabled {
            return None;
        }
        if !self.has_recent_snapshot(now) {
            self.gap();
        }
        let current = Snapshot::new(scanned, own_pid);
        let advisory = if let Some(watch) = &mut self.watch {
            watch.observe(&current, now).then_some(Advisory::End)
        } else if can_offer {
            self.offer(&current, settings, now).map(Advisory::Review)
        } else {
            None
        };
        self.active = current;
        self.observed_at = Some(now);
        advisory
    }

    fn offer(
        &mut self,
        current: &Snapshot,
        settings: &Settings,
        now: Instant,
    ) -> Option<DetectedApp> {
        self.offered
            .retain(|_, at| now.duration_since(*at) < OFFER_COOLDOWN);
        for name in &settings.apps {
            let key = app_key(name);
            if self.active.apps.contains_key(&key) || self.offered.contains_key(&key) {
                continue;
            }
            if let Some(&pid) = current.apps.get(&key) {
                self.offered.insert(key.clone(), now);
                return Some(DetectedApp {
                    key,
                    process: ProcessChoice {
                        pid,
                        name: name.clone(),
                    },
                });
            }
        }
        None
    }

    pub fn still_relevant(&self, advisory: &Advisory, now: Instant) -> bool {
        self.has_recent_snapshot(now)
            && match advisory {
                Advisory::Review(app) => self.active.apps.contains_key(&app.key),
                Advisory::End => self
                    .watch
                    .as_ref()
                    .is_some_and(|watch| !watch.is_live(&self.active)),
            }
    }

    pub fn current_process(&self, app: &DetectedApp) -> Option<ProcessChoice> {
        self.active.apps.get(&app.key).map(|&pid| ProcessChoice {
            pid,
            name: app.process.name.clone(),
        })
    }
}

#[derive(Default)]
struct EndWatch {
    groups: BTreeSet<String>,
    explicit_pid: Option<u32>,
    saw_activity: bool,
    quiet_since: Option<Instant>,
    advised: bool,
}

impl EndWatch {
    fn is_live(&self, active: &Snapshot) -> bool {
        self.explicit_pid
            .is_some_and(|pid| active.pids.contains(&pid))
            || self.groups.iter().any(|app| active.apps.contains_key(app))
    }

    fn observe(&mut self, active: &Snapshot, now: Instant) -> bool {
        if self.is_live(active) {
            self.saw_activity = true;
            self.quiet_since = None;
            return false;
        }
        if !self.saw_activity || self.advised {
            return false;
        }
        let since = *self.quiet_since.get_or_insert(now);
        if now.duration_since(since) >= END_DEBOUNCE {
            self.advised = true;
        }
        self.advised
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activity(pid: u32, names: &[&str]) -> MicrophoneActivity {
        MicrophoneActivity {
            pid,
            app_ids: names.iter().map(|name| (*name).into()).collect(),
        }
    }

    #[test]
    fn defaults_group_os_identifiers_and_accept_exact_custom_apps() {
        let mut settings = Settings::default();
        assert!(settings.enabled);
        assert!(!settings.add(" MS-Teams.EXE "));
        assert!(!settings.add("us.zoom.xos"));
        assert!(!settings.add("com.cisco.webexmeetingsapp"));
        assert!(settings.add(" Custom Meeting.exe "));
        assert!(!settings.add("custom meeting"));
        assert!(!settings.add("folder/app.exe"));
        assert!(!settings.add(".exe"));
        let mut policy = Policy::default();
        let at = Instant::now();
        assert_eq!(
            policy.observe(
                &[
                    activity(77, &["ms-teams.exe"]),
                    activity(2, &["com.google.Chrome"]),
                    activity(3, &["not-webex.exe"]),
                    activity(4, &["Custom Meeting"]),
                ],
                &settings,
                77,
                true,
                at,
            ),
            Some(Advisory::Review(DetectedApp {
                key: "custom meeting".into(),
                process: ProcessChoice {
                    pid: 4,
                    name: "Custom Meeting.exe".into()
                },
            }))
        );
    }

    #[test]
    fn offers_only_on_a_new_group_and_cools_down_across_process_aliases() {
        let settings = Settings::default();
        let mut policy = Policy::default();
        let at = Instant::now();
        let teams = [activity(3, &["ms-teams.exe"])];
        let other_teams_process = [activity(9, &["com.microsoft.teams2"])];
        let observe = |policy: &mut Policy, input: &[MicrophoneActivity], offer, seconds| {
            policy.observe(
                input,
                &settings,
                77,
                offer,
                at + Duration::from_secs(seconds),
            )
        };
        assert!(observe(&mut policy, &teams, false, 0).is_none());
        assert!(observe(&mut policy, &other_teams_process, true, 1).is_none());
        assert!(observe(&mut policy, &[], true, 2).is_none());
        let offer = observe(&mut policy, &teams, true, 3).unwrap();
        assert!(matches!(offer, Advisory::Review(_)));
        assert!(policy.still_relevant(&offer, at + Duration::from_secs(3)));
        assert!(observe(&mut policy, &[], true, 4).is_none());
        assert!(!policy.still_relevant(&offer, at + Duration::from_secs(4)));
        assert!(observe(&mut policy, &other_teams_process, true, 5).is_none());
        assert!(observe(&mut policy, &[], true, 62).is_none());
        assert!(observe(&mut policy, &other_teams_process, true, 63).is_some());
    }

    #[test]
    fn watches_all_initial_apps_and_requires_continuous_observed_quiet() {
        let settings = Settings::default();
        let mut policy = Policy::default();
        let at = Instant::now();
        let observe = |policy: &mut Policy, input: &[MicrophoneActivity], seconds| {
            policy.observe(
                input,
                &settings,
                77,
                false,
                at + Duration::from_secs(seconds),
            )
        };
        let zoom = activity(4, &["zoom.exe"]);
        let teams = [activity(3, &["ms-teams.exe"])];
        let two = [teams[0].clone(), zoom.clone()];
        assert!(observe(&mut policy, &two, 0).is_none());
        policy.arm(None, &settings, at);
        assert!(observe(&mut policy, &teams, 1).is_none());
        assert!(observe(&mut policy, &[activity(8, &["us.zoom.xos"])], 4).is_none());
        assert!(observe(&mut policy, &[], 5).is_none());
        assert!(observe(&mut policy, &teams, 6).is_none()); // reconnect cancels the grace period
        assert!(observe(&mut policy, &[], 7).is_none());
        policy.gap(); // an unreadable tick cannot advance the grace period
        assert!(observe(&mut policy, &[], 10).is_none());
        assert!(observe(&mut policy, &[], 12).is_none());
        assert_eq!(observe(&mut policy, &[], 13), Some(Advisory::End));
        assert!(observe(&mut policy, &[], 14).is_none());
        assert!(observe(&mut policy, &[zoom], 15).is_none());
        assert!(!policy.still_relevant(&Advisory::End, at + Duration::from_secs(15)));
    }

    #[test]
    fn explicit_process_can_have_no_reported_name_and_must_first_be_seen() {
        let settings = Settings::default();
        let mut policy = Policy::default();
        let at = Instant::now();
        let target = ProcessChoice {
            pid: 8,
            name: "Webex Meetings".into(),
        };
        let observe = |policy: &mut Policy, input: &[MicrophoneActivity], seconds| {
            policy.observe(
                input,
                &settings,
                77,
                false,
                at + Duration::from_secs(seconds),
            )
        };
        policy.arm(Some(&target), &settings, at);
        assert!(observe(&mut policy, &[], 5).is_none());
        assert!(observe(&mut policy, &[activity(8, &[])], 6).is_none());
        assert!(observe(&mut policy, &[], 7).is_none());
        assert_eq!(observe(&mut policy, &[], 10), Some(Advisory::End));
        policy.disarm();
        assert!(!policy.still_relevant(&Advisory::End, at + Duration::from_secs(10)));
    }
}
