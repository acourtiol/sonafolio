use crate::appearance::Language;
use localscribe_recorder::{
    AudioActivity, ProcessChoice, RemoteTarget, playback_activity, running_processes,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AudioPreference {
    #[default]
    Microphone,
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
}

impl From<ProcessChoice> for ProcessAudio {
    fn from(process: ProcessChoice) -> Self {
        Self {
            process,
            playback_identity: None,
        }
    }
}

impl Default for MeetingAudio {
    fn default() -> Self {
        Self::Preferred(AudioPreference::Microphone)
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

    pub(super) fn resolve(self) -> ResolvedAudio {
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
        ResolvedAudio {
            target,
            app,
            playback_identity,
            automatic,
        }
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
    PlaybackUnavailable,
}

impl AutomaticRoute {
    fn target(&self) -> (RemoteTarget, Option<String>) {
        match self {
            Self::Isolated { process, .. } => (
                RemoteTarget::Process(process.pid),
                Some(process.name.clone()),
            ),
            Self::Shared(name) => (RemoteTarget::System, Some((*name).into())),
            Self::SharedBrowserProcess => (RemoteTarget::System, Some("WebView2".into())),
            Self::NoMeetingPlayback | Self::PlaybackUnavailable => (RemoteTarget::System, None),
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
        |_| AutomaticRoute::PlaybackUnavailable,
        choose_automatic_route,
    )
}

pub(super) struct AppChoices {
    pub isolated: Vec<ProcessAudio>,
    pub shared: BTreeSet<&'static str>,
    pub playback_unavailable: bool,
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

    fn playing(pid: u32, id: &str) -> AudioActivity {
        AudioActivity {
            pid,
            app_ids: vec![id.to_owned()],
        }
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
        .resolve();
        assert_eq!(manual.target, RemoteTarget::Process(3));
        assert!(manual.automatic.is_none());
        let browser = MeetingAudio::Preferred(AudioPreference::Browser).resolve();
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
        let manual = MeetingAudio::Process(choices.isolated[0].clone()).resolve();
        assert_eq!(manual.target, RemoteTarget::Process(4));
        assert_eq!(manual.app.as_deref(), Some("player-fixture"));
        assert_eq!(manual.playback_identity.as_deref(), Some("player-fixture"));
    }
}
