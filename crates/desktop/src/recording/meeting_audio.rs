use crate::appearance::Language;
use localscribe_recorder::{
    AudioActivity, ProcessChoice, RemoteTarget, playback_activity, running_processes,
};
use serde::{Deserialize, Serialize};
#[cfg(any(not(windows), test))]
use std::collections::BTreeMap;
use std::{collections::BTreeSet, io};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AudioPreference {
    Microphone,
    #[default]
    Automatic,
    System,
    Browser,
    Teams,
    App,
}

impl AudioPreference {
    pub(crate) const ALL: [Self; 6] = [
        Self::Automatic,
        Self::Microphone,
        Self::System,
        Self::Browser,
        Self::Teams,
        Self::App,
    ];

    pub(crate) fn supports_platform(self) -> bool {
        match self {
            Self::Teams | Self::App => cfg!(any(windows, target_os = "macos")),
            Self::System | Self::Automatic => localscribe_recorder::supports_system_audio(),
            Self::Microphone | Self::Browser => true,
        }
    }

    pub(super) fn needs_process(self) -> bool {
        matches!(self, Self::Teams | Self::App)
    }

    pub(crate) fn label(self, locale: Language) -> &'static str {
        match self {
            Self::Microphone => locale.pick("Microphone only", "Microphone uniquement"),
            Self::Automatic => locale.pick("Automatic", "Automatique"),
            Self::System => locale.pick("System audio", "Audio système"),
            Self::Teams => locale.pick("Teams desktop", "Application Teams"),
            Self::App => locale.pick("Choose another app", "Choisir une autre application"),
            Self::Browser => locale.pick("Chrome meeting tab", "Onglet de réunion Chrome"),
        }
    }

    pub(crate) fn disclosure(self, locale: Language) -> Option<&'static str> {
        match self {
            Self::Automatic => Some(locale.pick(
                "Your microphone and computer playback, including other apps and notifications.",
                "Votre micro et le son de l’ordinateur, y compris les autres applications et notifications.",
            )),
            Self::System => Some(locale.pick(
                "Requires computer playback. Your microphone is recorded alongside it.",
                "Le son système est requis. Votre micro est enregistré en parallèle.",
            )),
            Self::Browser => Some(locale.pick(
                "Pair the meeting tab when you start recording.",
                "Associez l’onglet de réunion au début de l’enregistrement.",
            )),
            Self::Teams => Some(locale.pick(
                "Choose a Teams window or audio process. Its other sounds may also be recorded.",
                "Choisissez une fenêtre ou un processus audio Teams. Ses autres sons peuvent aussi être enregistrés.",
            )),
            Self::App => Some(locale.pick(
                "Choose the app whose playback you want to record with your microphone.",
                "Choisissez l’application dont vous souhaitez enregistrer le son avec votre micro.",
            )),
            Self::Microphone => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum MeetingAudio {
    Preferred(AudioPreference),
    Process(ProcessAudio),
}

#[derive(Clone, Debug)]
pub(super) struct ProcessAudio {
    pub process: ProcessChoice,
    playback_identity: Option<String>,
    teams_root: Option<TeamsRoot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TeamsRoot {
    window_id: u64,
    pid: u32,
    title: String,
    image: String,
}

impl ProcessAudio {
    pub(super) fn window_title(&self) -> Option<&str> {
        self.teams_root.as_ref().map(|root| root.title.as_str())
    }
}

impl From<ProcessChoice> for ProcessAudio {
    fn from(process: ProcessChoice) -> Self {
        Self {
            process,
            playback_identity: None,
            teams_root: None,
        }
    }
}

impl Default for MeetingAudio {
    fn default() -> Self {
        Self::Preferred(AudioPreference::Automatic)
    }
}

impl MeetingAudio {
    pub(super) fn preference(&self) -> Option<AudioPreference> {
        match self {
            Self::Preferred(preference) => Some(*preference),
            Self::Process(_) => None,
        }
    }

    pub(super) fn picker_choice(&self) -> AudioPreference {
        match self {
            Self::Preferred(choice) => *choice,
            Self::Process(choice) if choice.process.name == "Teams" => AudioPreference::Teams,
            Self::Process(_) => AudioPreference::App,
        }
    }

    pub(super) fn process(&self) -> Option<&ProcessChoice> {
        match self {
            Self::Process(choice) => Some(&choice.process),
            Self::Preferred(_) => None,
        }
    }

    pub(super) fn resolve(self) -> io::Result<ResolvedAudio> {
        if let Self::Process(choice) = &self
            && let Some(root) = &choice.teams_root
        {
            let windows = localscribe_recorder::teams_windows()?;
            let roots = windows
                .iter()
                .map(teams_root_from_window)
                .collect::<Vec<_>>();
            if !teams_root_still_present(root, &roots, std::process::id()) {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "The selected Teams window is no longer available. Choose it again.",
                ));
            }
        }
        let (target, app, playback_identity, automatic) = match self {
            Self::Process(choice) => (
                RemoteTarget::Process(choice.process.pid),
                Some(choice.process.name),
                choice.playback_identity,
                None,
            ),
            Self::Preferred(AudioPreference::Microphone) => (RemoteTarget::None, None, None, None),
            Self::Preferred(AudioPreference::Browser) => (RemoteTarget::Browser, None, None, None),
            Self::Preferred(AudioPreference::System) => (RemoteTarget::System, None, None, None),
            Self::Preferred(AudioPreference::Automatic) => {
                let route = scan();
                (route.target()?, None, None, Some(route))
            }
            Self::Preferred(AudioPreference::Teams | AudioPreference::App) => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "Choose an audio process before starting.",
                ));
            }
        };
        Ok(ResolvedAudio {
            target,
            app,
            playback_identity,
            automatic,
        })
    }
}

pub(super) struct ResolvedAudio {
    pub target: RemoteTarget,
    pub app: Option<String>,
    pub playback_identity: Option<String>,
    pub automatic: Option<AutomaticRoute>,
}

impl ResolvedAudio {
    pub(super) fn remote(&self) -> localscribe_recorder::RemoteAudio {
        localscribe_recorder::RemoteAudio {
            target: self.target,
            app: self.app.clone(),
            playback_identity: self.playback_identity.clone(),
            automatic_system_fallback: false,
        }
    }

    pub(super) fn isolated_process(&self) -> Option<ProcessChoice> {
        match (self.target, &self.app) {
            (RemoteTarget::Process(pid), Some(name)) => Some(ProcessChoice {
                pid,
                name: name.clone(),
            }),
            _ => None,
        }
    }
}

pub(super) fn source_name(
    source: &localscribe_recorder::RemoteAudio,
    automatic: Option<&AutomaticRoute>,
    locale: Language,
) -> String {
    if source.target == RemoteTarget::System && automatic == Some(&AutomaticRoute::Ready) {
        return Language::pick(locale, "Computer playback", "Son de l’ordinateur").into();
    }
    match (source.target, source.app.as_deref()) {
        (RemoteTarget::None, _) => AudioPreference::Microphone.label(locale).into(),
        (RemoteTarget::System, _) => AudioPreference::System.label(locale).into(),
        (RemoteTarget::Browser, _) => AudioPreference::Browser.label(locale).into(),
        (RemoteTarget::Process(_), Some(app)) => locale.pick(
            format!("{app} audio only"),
            format!("Audio de {app} uniquement"),
        ),
        (RemoteTarget::Process(_), None) => locale
            .pick("Selected app only", "Application sélectionnée uniquement")
            .into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AutomaticRoute {
    Ready,
    Unavailable,
}

impl AutomaticRoute {
    fn target(self) -> io::Result<RemoteTarget> {
        match self {
            Self::Ready => Ok(RemoteTarget::System),
            Self::Unavailable => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Computer playback is unavailable.",
            )),
        }
    }

    pub(super) fn description(self, locale: Language) -> &'static str {
        match self {
            Self::Ready => locale.pick(
                "Computer playback selected",
                "Son de l’ordinateur sélectionné",
            ),
            Self::Unavailable => locale.pick(
                "Computer playback unavailable",
                "Son de l’ordinateur indisponible",
            ),
        }
    }
}

pub(super) fn scan() -> AutomaticRoute {
    #[cfg(target_os = "linux")]
    let available = localscribe_recorder::playback_monitor_available();
    #[cfg(not(target_os = "linux"))]
    let available = localscribe_recorder::supports_system_audio();
    if available {
        AutomaticRoute::Ready
    } else {
        AutomaticRoute::Unavailable
    }
}

pub(super) struct AppChoices {
    pub isolated: Vec<ProcessAudio>,
    pub shared: BTreeSet<&'static str>,
    pub playback_unavailable: bool,
    pub teams_search: bool,
}

pub(super) fn find_app_choices() -> io::Result<AppChoices> {
    let active = playback_activity();
    let running = running_processes();
    match (active, running) {
        (Err(error), Err(_)) => Err(error),
        (active, running) => {
            let mut choices = manual_choices(
                active.as_deref().unwrap_or_default(),
                running.unwrap_or_default(),
                std::process::id(),
            );
            choices.playback_unavailable = active.is_err();
            Ok(choices)
        }
    }
}

/// Only offer a process whose active playback identity belongs exclusively to Teams.
/// WebView and unknown processes cannot safely be attributed to a Teams meeting.
pub(super) fn find_teams_choices() -> io::Result<AppChoices> {
    #[cfg(windows)]
    {
        let windows = localscribe_recorder::teams_windows()?;
        let roots = windows
            .iter()
            .map(teams_root_from_window)
            .collect::<Vec<_>>();
        return Ok(teams_root_choices(&roots, std::process::id()));
    }
    #[cfg(not(windows))]
    {
        let activity = playback_activity()?;
        Ok(teams_choices(&activity, std::process::id()))
    }
}

fn teams_root_from_window(window: &localscribe_recorder::TeamsWindow) -> TeamsRoot {
    TeamsRoot {
        window_id: window.id(),
        pid: window.process_id(),
        title: window.title().into(),
        image: window.application_id().into(),
    }
}

fn valid_teams_root(root: &TeamsRoot, own_pid: u32) -> bool {
    root.window_id != 0
        && root.pid != 0
        && root.pid != own_pid
        && !root.title.trim().is_empty()
        && (root.image.eq_ignore_ascii_case("ms-teams") || root.image.eq_ignore_ascii_case("teams"))
}

fn teams_root_still_present(selected: &TeamsRoot, current: &[TeamsRoot], own_pid: u32) -> bool {
    valid_teams_root(selected, own_pid) && current.iter().any(|root| root == selected)
}

#[cfg(any(windows, test))]
fn teams_root_choices(roots: &[TeamsRoot], own_pid: u32) -> AppChoices {
    let mut listed = BTreeSet::new();
    let isolated = roots
        .iter()
        .filter(|root| valid_teams_root(root, own_pid) && listed.insert(root.pid))
        .map(|root| ProcessAudio {
            process: ProcessChoice {
                pid: root.pid,
                name: "Teams".into(),
            },
            playback_identity: Some(root.image.clone()),
            teams_root: Some(root.clone()),
        })
        .collect();
    AppChoices {
        isolated,
        shared: BTreeSet::new(),
        playback_unavailable: false,
        teams_search: true,
    }
}

#[cfg(any(not(windows), test))]
fn teams_choices(activity: &[AudioActivity], own_pid: u32) -> AppChoices {
    let mut isolated = Vec::new();
    let mut by_pid: BTreeMap<u32, Vec<&str>> = BTreeMap::new();
    for session in activity {
        if session.pid == 0 || session.pid == own_pid {
            continue;
        }
        let identities = by_pid.entry(session.pid).or_default();
        if session.app_ids.is_empty() {
            identities.push("");
        } else {
            identities.extend(session.app_ids.iter().map(String::as_str));
        }
    }
    for (pid, identities) in by_pid {
        if !identities
            .iter()
            .all(|id| recognized_app(id) == Some(App::Teams))
        {
            continue;
        }
        isolated.push(ProcessAudio {
            process: ProcessChoice {
                pid,
                name: "Teams".into(),
            },
            playback_identity: identities.first().map(|id| (*id).to_owned()),
            teams_root: None,
        });
    }
    isolated.sort_by_key(|choice| choice.process.pid);
    AppChoices {
        isolated,
        shared: BTreeSet::new(),
        playback_unavailable: false,
        teams_search: true,
    }
}

fn manual_choices(
    activity: &[AudioActivity],
    known_running: Vec<ProcessChoice>,
    own_pid: u32,
) -> AppChoices {
    let mut isolated = Vec::new();
    let mut shared = BTreeSet::new();
    let mut listed = BTreeSet::new();
    for session in activity {
        let pid = session.pid;
        if pid == 0 || pid == own_pid {
            continue;
        }
        let ids = session.app_ids.iter().filter(|id| !id.trim().is_empty());
        let recognized = ids
            .clone()
            .filter_map(|id| recognized_app(id).map(|app| (app, id)))
            .min();
        let (label, identity) = match recognized {
            Some((app, id)) if app.can_isolate() => (app.label(), id),
            Some((app, _)) => {
                shared.insert(app.label());
                listed.insert(pid);
                continue;
            }
            None => {
                let Some(id) = ids.min() else { continue };
                (id.as_str(), id)
            }
        };
        if listed.insert(pid) {
            isolated.push(ProcessAudio {
                process: ProcessChoice {
                    pid,
                    name: label.into(),
                },
                playback_identity: Some(identity.clone()),
                teams_root: None,
            });
        }
    }
    for process in known_running {
        if listed.insert(process.pid) {
            isolated.push(process.into());
        }
    }
    isolated.sort_by_cached_key(|choice| {
        (choice.process.name.to_ascii_lowercase(), choice.process.pid)
    });
    AppChoices {
        isolated,
        shared,
        playback_unavailable: false,
        teams_search: false,
    }
}

// Prefer Cisco's audio host if both Webex processes have active streams.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum App {
    WebexHost,
    Webex,
    Zoom,
    Teams,
    Chrome,
    Edge,
    Firefox,
    Safari,
    Brave,
    Opera,
    WebView,
}

impl App {
    fn can_isolate(self) -> bool {
        matches!(self, Self::WebexHost | Self::Webex | Self::Zoom)
    }

    fn label(self) -> &'static str {
        match self {
            Self::WebexHost | Self::Webex => "Webex",
            Self::Zoom => "Zoom",
            Self::Teams => "Teams",
            Self::Chrome => "Chrome",
            Self::Edge => "Microsoft Edge",
            Self::Firefox => "Firefox",
            Self::Safari => "Safari",
            Self::Brave => "Brave",
            Self::Opera => "Opera",
            Self::WebView => "WebView2",
        }
    }
}

fn recognized_app(id: &str) -> Option<App> {
    let id = id.trim().to_ascii_lowercase();
    let in_bundle = |bundle: &str| {
        id.strip_prefix(bundle)
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('.'))
    };
    match id.as_str() {
        "ciscocollabhost" => Some(App::WebexHost),
        "webex" => Some(App::Webex),
        "zoom" => Some(App::Zoom),
        "ms-teams" | "teams" => Some(App::Teams),
        "chrome" => Some(App::Chrome),
        "msedge" => Some(App::Edge),
        "firefox" => Some(App::Firefox),
        "brave" => Some(App::Brave),
        "opera" => Some(App::Opera),
        "msedgewebview2" => Some(App::WebView),
        _ if in_bundle("com.cisco.webexmeetingsapp") || in_bundle("cisco-systems.spark") => {
            Some(App::Webex)
        }
        _ if in_bundle("us.zoom.xos") => Some(App::Zoom),
        _ if in_bundle("com.microsoft.teams") || in_bundle("com.microsoft.teams2") => {
            Some(App::Teams)
        }
        _ if in_bundle("com.google.chrome") => Some(App::Chrome),
        _ if in_bundle("com.microsoft.edgemac") => Some(App::Edge),
        _ if in_bundle("org.mozilla.firefox") => Some(App::Firefox),
        _ if in_bundle("com.apple.safari") => Some(App::Safari),
        _ if in_bundle("com.brave.browser") => Some(App::Brave),
        _ if in_bundle("com.operasoftware.opera") => Some(App::Opera),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn teams_windows_choose_roots_without_playback_and_reject_stale_or_helpers() {
        let root = TeamsRoot {
            window_id: 10,
            pid: 40,
            title: "Meeting A".into(),
            image: "ms-teams".into(),
        };
        let helper = TeamsRoot {
            window_id: 11,
            pid: 41,
            title: "WebView".into(),
            image: "msedgewebview2".into(),
        };
        let second = TeamsRoot {
            window_id: 12,
            pid: 42,
            title: "Meeting B".into(),
            image: "Teams".into(),
        };
        let duplicate = TeamsRoot {
            window_id: 13,
            title: "Teams main".into(),
            ..root.clone()
        };
        let one = teams_root_choices(&[root.clone(), helper.clone(), duplicate], 99);
        assert_eq!(one.isolated.len(), 1);
        assert_eq!(one.isolated[0].process.pid, 40);
        assert_eq!(
            one.isolated[0].playback_identity.as_deref(),
            Some("ms-teams")
        );
        assert!(teams_root_still_present(
            &root,
            &[root.clone(), helper.clone()],
            99
        ));
        assert!(!teams_root_still_present(&root, &[helper], 99));
        assert!(!teams_root_still_present(
            &root,
            &[TeamsRoot {
                title: "Replaced".into(),
                ..root.clone()
            }],
            99
        ));
        let two = teams_root_choices(&[root, second], 99);
        assert_eq!(
            two.isolated
                .iter()
                .map(|choice| choice.process.pid)
                .collect::<Vec<_>>(),
            [40, 42]
        );
        assert_eq!(two.isolated[1].window_title(), Some("Meeting B"));
    }

    fn playing(pid: u32, id: &str) -> AudioActivity {
        AudioActivity {
            pid,
            app_ids: vec![id.to_owned()],
        }
    }

    #[test]
    fn teams_picker_excludes_shared_unknown_and_own_processes() {
        let mixed = AudioActivity {
            pid: 7,
            app_ids: vec!["ms-teams".into(), "msedgewebview2".into()],
        };
        let choices = teams_choices(
            &[
                playing(2, "ms-teams"),
                playing(3, "msedgewebview2"),
                playing(4, "com.microsoft.teams2.helper"),
                playing(5, "com.microsoft.teams20"),
                playing(9, "teams"),
                playing(11, "ms-teams"),
                playing(11, "msedgewebview2"),
                mixed,
            ],
            9,
        );
        let pids: Vec<_> = choices
            .isolated
            .iter()
            .map(|choice| choice.process.pid)
            .collect();
        assert_eq!(pids, [2, 4]);
        assert_eq!(
            choices.isolated[0].playback_identity.as_deref(),
            Some("ms-teams")
        );
    }

    #[test]
    fn automatic_requests_system_playback_or_requires_a_new_choice() {
        assert_eq!(
            AutomaticRoute::Ready.target().unwrap(),
            RemoteTarget::System
        );
        assert!(AutomaticRoute::Unavailable.target().is_err());
        for preference in [AudioPreference::Teams, AudioPreference::App] {
            assert!(MeetingAudio::Preferred(preference).resolve().is_err());
        }
    }

    #[test]
    fn explicit_choices_keep_their_source() {
        let manual = MeetingAudio::Process(
            ProcessChoice {
                pid: 3,
                name: "Zoom".into(),
            }
            .into(),
        )
        .resolve()
        .unwrap();
        assert_eq!(manual.target, RemoteTarget::Process(3));
        assert!(manual.automatic.is_none());
        let browser = MeetingAudio::Preferred(AudioPreference::Browser)
            .resolve()
            .unwrap();
        assert_eq!(browser.target, RemoteTarget::Browser);
        assert!(browser.automatic.is_none());
    }

    #[test]
    fn manual_picker_keeps_shared_and_own_playback_out_of_the_isolated_choices() {
        let choices = manual_choices(
            &[
                playing(3, "chrome"),
                playing(2, "com.microsoft.teams2"),
                playing(4, "player-fixture"),
                playing(8, "us.zoom.xos.helper"),
                playing(13, "localscribe-desktop"),
            ],
            vec![
                ProcessChoice {
                    pid: 8,
                    name: "Zoom".into(),
                },
                ProcessChoice {
                    pid: 9,
                    name: "Webex".into(),
                },
            ],
            13,
        );
        assert_eq!(
            choices.shared.into_iter().collect::<Vec<_>>(),
            ["Chrome", "Teams"]
        );
        let isolated: Vec<_> = choices
            .isolated
            .iter()
            .map(|choice| choice.process.pid)
            .collect();
        assert_eq!(isolated, [4, 9, 8]);
        let manual = MeetingAudio::Process(choices.isolated[0].clone())
            .resolve()
            .unwrap();
        assert_eq!(manual.target, RemoteTarget::Process(4));
        assert_eq!(manual.app.as_deref(), Some("player-fixture"));
        assert_eq!(manual.playback_identity.as_deref(), Some("player-fixture"));
    }
}
