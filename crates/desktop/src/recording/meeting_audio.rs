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
}

impl AudioPreference {
    pub(crate) const ALL: [Self; 4] = [
        Self::Microphone,
        Self::Automatic,
        Self::System,
        Self::Browser,
    ];

    pub(crate) fn supports_platform(self) -> bool {
        !matches!(self, Self::Automatic | Self::System)
            || localscribe_recorder::supports_system_audio()
    }

    pub(super) fn available(self) -> Self {
        if self.supports_platform() {
            self
        } else {
            Self::Microphone
        }
    }

    pub(crate) fn label(self, locale: Language) -> &'static str {
        match self {
            Self::Microphone => locale.pick("Microphone only", "Microphone uniquement"),
            Self::Automatic => {
                locale.pick("Automatic meeting audio", "Audio de réunion automatique")
            }
            Self::System => locale.pick("System audio", "Audio système"),
            Self::Browser => locale.pick("Chrome meeting tab", "Onglet de réunion Chrome"),
        }
    }

    pub(crate) fn disclosure(self, locale: Language) -> Option<&'static str> {
        match self {
            Self::Automatic => Some(locale.pick(
                "Automatic can use system audio, which may include sound from other apps.",
                "Le mode automatique peut utiliser l’audio système, qui peut inclure le son d’autres applications.",
            )),
            Self::System => Some(locale.pick(
                "System audio may include sound from other apps.",
                "L’audio système peut inclure le son d’autres applications.",
            )),
            Self::Browser => Some(locale.pick(
                "Pair the meeting tab when you start recording.",
                "Associez l’onglet de réunion au début de l’enregistrement.",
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
                let (target, app) = route.target();
                (
                    target,
                    app,
                    route.playback_identity().map(str::to_owned),
                    Some(route),
                )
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
            automatic_system_fallback: self.target == RemoteTarget::System
                && self.automatic.is_some(),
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
    if source.automatic_system_fallback
        && let Some(route) = automatic
        && route.target() == (source.target, source.app.clone())
    {
        return route.description(locale);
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AutomaticRoute {
    Isolated {
        process: ProcessChoice,
        playback_identity: String,
    },
    Shared(&'static str),
    SharedBrowserProcess,
    NoMeetingPlayback,
    #[cfg(any(not(target_os = "linux"), test))]
    PlaybackUnavailable,
    #[cfg(target_os = "linux")]
    LinuxPlayback(bool),
}

impl AutomaticRoute {
    pub(super) fn target(&self) -> (RemoteTarget, Option<String>) {
        match self {
            Self::Isolated { process, .. } => (
                RemoteTarget::Process(process.pid),
                Some(process.name.clone()),
            ),
            Self::Shared(name) => (RemoteTarget::System, Some((*name).into())),
            Self::SharedBrowserProcess => (RemoteTarget::System, Some("WebView2".into())),
            #[cfg(target_os = "linux")]
            Self::LinuxPlayback(available) => (
                if *available {
                    RemoteTarget::System
                } else {
                    RemoteTarget::None
                },
                None,
            ),
            Self::NoMeetingPlayback => (RemoteTarget::System, None),
            #[cfg(any(not(target_os = "linux"), test))]
            Self::PlaybackUnavailable => (RemoteTarget::System, None),
        }
    }

    fn playback_identity(&self) -> Option<&str> {
        match self {
            Self::Isolated {
                playback_identity, ..
            } => Some(playback_identity),
            _ => None,
        }
    }

    pub(super) fn description(&self, locale: Language) -> String {
        match self {
            Self::Isolated { process, .. } => locale.pick(
                format!("{} audio only", process.name),
                format!("Audio de {} uniquement", process.name),
            ),
            Self::Shared(name) => locale.pick(
                format!("System audio · {name} playback cannot be isolated automatically"),
                format!("Audio système · Impossible d’isoler automatiquement le son de {name}"),
            ),
            Self::SharedBrowserProcess => locale
                .pick(
                    "System audio · A shared browser process is playing audio",
                    "Audio système · Un processus de navigateur partagé lit du son",
                )
                .into(),
            Self::NoMeetingPlayback => locale
                .pick(
                    "System audio · No recognized meeting app is playing audio",
                    "Audio système · Aucune application de réunion reconnue ne lit de son",
                )
                .into(),
            #[cfg(target_os = "linux")]
            Self::LinuxPlayback(true) => locale
                .pick(
                    "Computer playback · Includes audio from other apps",
                    "Son de l’ordinateur · Inclut l’audio des autres applications",
                )
                .into(),
            #[cfg(target_os = "linux")]
            Self::LinuxPlayback(false) => locale
                .pick(
                    "Microphone only · No playback monitor available",
                    "Microphone uniquement · Aucune source de son système disponible",
                )
                .into(),
            #[cfg(any(not(target_os = "linux"), test))]
            Self::PlaybackUnavailable => locale
                .pick(
                    "System audio · Playback apps could not be checked",
                    "Audio système · Impossible de vérifier quelles applications lisent du son",
                )
                .into(),
        }
    }
}

pub(super) fn scan() -> AutomaticRoute {
    playback_activity().as_deref().map_or_else(
        |_| {
            #[cfg(target_os = "linux")]
            {
                AutomaticRoute::LinuxPlayback(localscribe_recorder::playback_monitor_available())
            }
            #[cfg(not(target_os = "linux"))]
            {
                AutomaticRoute::PlaybackUnavailable
            }
        },
        choose_automatic_route,
    )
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

fn choose_automatic_route(activity: &[AudioActivity]) -> AutomaticRoute {
    let best = activity
        .iter()
        .filter(|activity| activity.pid != 0)
        .flat_map(|activity| {
            activity
                .app_ids
                .iter()
                .filter_map(|id| recognized_app(id).map(|app| (app, activity.pid, id)))
        })
        .min_by_key(|(app, pid, id)| (*app, *pid, *id));
    match best {
        Some((app, pid, id)) if app.can_isolate() => AutomaticRoute::Isolated {
            process: ProcessChoice {
                pid,
                name: app.label().into(),
            },
            playback_identity: id.clone(),
        },
        Some((App::WebView, _, _)) => AutomaticRoute::SharedBrowserProcess,
        Some((app, _, _)) => AutomaticRoute::Shared(app.label()),
        None => AutomaticRoute::NoMeetingPlayback,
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
    fn prefers_dedicated_playback_and_targets_the_rendering_process() {
        let active = [
            playing(8, "com.microsoft.teams2"),
            playing(2, "Webex"),
            playing(44, "CiscoCollabHost"),
            playing(1, "us.zoom.xos"),
            playing(6, "ciscocollabhost"),
        ];
        let expected = (RemoteTarget::Process(6), Some("Webex".into()));
        assert_eq!(choose_automatic_route(&active).target(), expected);
        let mut reordered = active;
        reordered.reverse();
        assert_eq!(choose_automatic_route(&reordered).target(), expected);
        let helper = choose_automatic_route(&[playing(21, "us.zoom.xos.helper")]);
        assert_eq!(
            helper.target(),
            (RemoteTarget::Process(21), Some("Zoom".into()))
        );
        assert_eq!(helper.playback_identity(), Some("us.zoom.xos.helper"));
    }

    #[test]
    fn shared_apps_get_system_audio_without_an_isolated_pid() {
        let teams = choose_automatic_route(&[playing(3, "chrome"), playing(2, "ms-teams")]);
        assert_eq!(teams.target(), (RemoteTarget::System, Some("Teams".into())));
        let chrome = choose_automatic_route(&[playing(11, "com.google.Chrome.helper")]);
        assert_eq!(
            chrome.target(),
            (RemoteTarget::System, Some("Chrome".into()))
        );
        let webview = choose_automatic_route(&[playing(12, "msedgewebview2")]);
        assert_eq!(
            webview.target(),
            (RemoteTarget::System, Some("WebView2".into()))
        );
    }

    #[test]
    fn automatic_fallback_has_no_attribution_for_unknown_or_missing_playback() {
        let active = [
            playing(10, "zoomupdate"),
            playing(5, "us.zoom.xos-test"),
            playing(8, "com.microsoft.teams20"),
            playing(0, "zoom"),
        ];
        let route = choose_automatic_route(&active);
        assert_eq!(route, AutomaticRoute::NoMeetingPlayback);
        assert_eq!(route.target(), (RemoteTarget::System, None));
        assert_eq!(
            AutomaticRoute::PlaybackUnavailable.target(),
            (RemoteTarget::System, None)
        );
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
