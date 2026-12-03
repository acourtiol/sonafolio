//! System tray/menu-bar status and quick recording actions.
//!
//! `tray-icon` requires its native UI thread on Windows and macOS. Keep this value inside the
//! GPUI `Reader` and call `new`, `set_state`, and `drain_actions` on that UI thread.

use crate::appearance::Language;
use localscribe_recorder::Phase;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    not(any(test, target_os = "windows", target_os = "macos")),
    allow(dead_code)
)]
pub(super) enum TrayAction {
    Open,
    Start,
    PauseResume,
    Stop,
    OpenLibrary,
    Quit,
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod native {
    use super::{Language, Phase, TrayAction, action_allowed, phase_label};
    use tray_icon::{
        Icon, TrayIcon, TrayIconBuilder,
        menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    };
    #[cfg(windows)]
    use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

    const OPEN: &str = "localscribe.tray.open";
    const START: &str = "localscribe.tray.start";
    const PAUSE_RESUME: &str = "localscribe.tray.pause_resume";
    const STOP: &str = "localscribe.tray.stop";
    const OPEN_LIBRARY: &str = "localscribe.tray.open_library";
    const QUIT: &str = "localscribe.tray.quit";

    pub struct StatusTray {
        _icon: TrayIcon,
        state: Option<(Option<Phase>, Language)>,
        status: MenuItem,
        open: MenuItem,
        start: MenuItem,
        pause_resume: MenuItem,
        open_library: MenuItem,
        quit: MenuItem,
        stop: MenuItem,
    }

    impl StatusTray {
        pub fn can_hide_window(&self) -> bool {
            #[cfg(windows)]
            {
                let (phase, locale) = self.state.unwrap_or((None, Language::English));
                self._icon
                    .set_tooltip(Some(format!("Sonafolio · {}", phase_label(phase, locale))))
                    .is_ok()
            }
            #[cfg(not(windows))]
            {
                true
            }
        }

        pub fn new() -> Result<Self, String> {
            let status =
                MenuItem::with_id("localscribe.tray.status", "Sonafolio · Ready", false, None);
            let open = MenuItem::with_id(OPEN, "Open Sonafolio", true, None);
            let start = MenuItem::with_id(START, "Start recording", true, None);
            let pause_resume = MenuItem::with_id(PAUSE_RESUME, "Pause recording", false, None);
            let stop = MenuItem::with_id(STOP, "Stop recording", false, None);
            let open_library =
                MenuItem::with_id(OPEN_LIBRARY, "Open recordings library", true, None);
            let quit = MenuItem::with_id(QUIT, "Quit Sonafolio", true, None);
            let separator_one = PredefinedMenuItem::separator();
            let separator_two = PredefinedMenuItem::separator();
            let menu = Menu::with_items(&[
                &status,
                &separator_one,
                &open,
                &start,
                &pause_resume,
                &stop,
                &separator_two,
                &open_library,
                &quit,
            ])
            .map_err(|error| format!("Could not create the status menu: {error}"))?;
            let icon = create_icon(None)
                .map_err(|error| format!("Could not create the status icon: {error}"))?;
            let builder = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("Sonafolio · Ready");
            #[cfg(windows)]
            let builder = builder.with_menu_on_left_click(false);
            #[cfg(target_os = "macos")]
            let builder = builder.with_icon_templated(icon);
            #[cfg(not(target_os = "macos"))]
            let builder = builder.with_icon(icon);
            let tray = builder
                .build()
                .map_err(|error| format!("Could not create the system status icon: {error}"))?;

            let mut tray = Self {
                _icon: tray,
                state: None,
                status,
                open,
                start,
                pause_resume,
                stop,
                open_library,
                quit,
            };
            tray.set_state(None, Language::English);
            Ok(tray)
        }

        pub fn set_state(&mut self, phase: Option<Phase>, locale: Language) {
            if self.state == Some((phase, locale)) {
                return;
            }
            let previous_phase = self.state.map(|(phase, _)| phase);
            self.state = Some((phase, locale));
            self.status
                .set_text(format!("Sonafolio · {}", phase_label(phase, locale)));
            self.open.set_text(match locale {
                Language::English => "Open Sonafolio",
                Language::French => "Ouvrir Sonafolio",
            });
            self.start.set_text(match locale {
                Language::English => "Start recording",
                Language::French => "Démarrer l’enregistrement",
            });
            self.pause_resume.set_text(match (phase, locale) {
                (Some(Phase::Paused), Language::English) => "Resume recording",
                (Some(Phase::Paused), Language::French) => "Reprendre l’enregistrement",
                (_, Language::English) => "Pause recording",
                (_, Language::French) => "Mettre l’enregistrement en pause",
            });
            self.stop.set_text(match locale {
                Language::English => "Stop recording",
                Language::French => "Arrêter l’enregistrement",
            });
            self.open_library.set_text(match locale {
                Language::English => "Open recordings library",
                Language::French => "Ouvrir la bibliothèque des enregistrements",
            });
            self.quit.set_text(match locale {
                Language::English => "Quit Sonafolio",
                Language::French => "Quitter Sonafolio",
            });

            self.start
                .set_enabled(action_allowed(TrayAction::Start, phase));
            self.pause_resume
                .set_enabled(action_allowed(TrayAction::PauseResume, phase));
            self.stop
                .set_enabled(action_allowed(TrayAction::Stop, phase));

            let tooltip = format!("Sonafolio · {}", phase_label(phase, locale));
            let _ = self._icon.set_tooltip(Some(tooltip));
            if previous_phase != Some(phase)
                && let Ok(icon) = create_icon(phase)
            {
                #[cfg(target_os = "macos")]
                let result = self._icon.set_icon_templated(Some(icon));
                #[cfg(not(target_os = "macos"))]
                let result = self._icon.set_icon(Some(icon));
                let _ = result;
            }
        }

        pub fn drain_actions(&mut self) -> Vec<TrayAction> {
            let phase = self.state.and_then(|(phase, _)| phase);
            let mut actions = Vec::new();
            #[cfg(windows)]
            while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                if matches!(event, TrayIconEvent::Click { ref id, button: MouseButton::Left, button_state: MouseButtonState::Up, .. } if id == self._icon.id())
                {
                    actions.push(TrayAction::Open);
                }
            }
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                let action = match event.id().as_ref() {
                    OPEN => Some(TrayAction::Open),
                    START => Some(TrayAction::Start),
                    PAUSE_RESUME => Some(TrayAction::PauseResume),
                    STOP => Some(TrayAction::Stop),
                    OPEN_LIBRARY => Some(TrayAction::OpenLibrary),
                    QUIT => Some(TrayAction::Quit),
                    _ => None,
                };
                if let Some(action) = action.filter(|action| action_allowed(*action, phase)) {
                    actions.push(action);
                }
            }
            actions
        }
    }

    fn create_icon(phase: Option<Phase>) -> Result<Icon, tray_icon::BadIcon> {
        const MASK: &[u8; 22 * 22] = include_bytes!("../../../assets/brand/tray-22.alpha");
        #[cfg(target_os = "windows")]
        let color = match phase {
            Some(Phase::Recording) => [245, 162, 127],
            Some(Phase::Paused) => [228, 185, 105],
            Some(Phase::Finalizing | Phase::Transcribing) => [150, 178, 210],
            None => [168, 180, 203],
        };
        #[cfg(target_os = "macos")]
        let color = {
            let _ = phase;
            [0, 0, 0]
        };
        let mut pixels = Vec::with_capacity(MASK.len() * 4);
        for alpha in MASK {
            pixels.extend_from_slice(&[color[0], color[1], color[2], *alpha]);
        }
        Icon::from_rgba(pixels, 22, 22)
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
mod native {
    use super::{Language, Phase, TrayAction};

    pub struct StatusTray;

    impl StatusTray {
        pub fn can_hide_window(&self) -> bool {
            false
        }

        pub fn new() -> Result<Self, String> {
            Err("The system tray is unavailable on this platform.".into())
        }

        pub fn set_state(&mut self, _: Option<Phase>, _: Language) {}

        pub fn drain_actions(&mut self) -> Vec<TrayAction> {
            Vec::new()
        }
    }
}

pub(super) use native::StatusTray;

#[cfg(any(test, target_os = "windows", target_os = "macos"))]
fn phase_label(phase: Option<Phase>, locale: Language) -> &'static str {
    match (phase, locale) {
        (None, Language::English) => "Ready",
        (None, Language::French) => "Prêt",
        (Some(Phase::Recording), Language::English) => "Recording",
        (Some(Phase::Recording), Language::French) => "Enregistrement",
        (Some(Phase::Paused), Language::English) => "Paused",
        (Some(Phase::Paused), Language::French) => "En pause",
        (Some(Phase::Finalizing), Language::English) => "Finalizing",
        (Some(Phase::Finalizing), Language::French) => "Finalisation",
        (Some(Phase::Transcribing), Language::English) => "Transcribing",
        (Some(Phase::Transcribing), Language::French) => "Transcription",
    }
}

#[cfg(any(test, target_os = "windows", target_os = "macos"))]
fn action_allowed(action: TrayAction, phase: Option<Phase>) -> bool {
    match action {
        TrayAction::Start => phase.is_none(),
        TrayAction::PauseResume | TrayAction::Stop => {
            matches!(phase, Some(Phase::Recording | Phase::Paused))
        }
        TrayAction::Open | TrayAction::OpenLibrary | TrayAction::Quit => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_enablement_tracks_recording_lifecycle() {
        assert!(action_allowed(TrayAction::Start, None));
        assert!(!action_allowed(TrayAction::PauseResume, None));
        for phase in [Phase::Recording, Phase::Paused] {
            assert!(!action_allowed(TrayAction::Start, Some(phase)));
            assert!(action_allowed(TrayAction::PauseResume, Some(phase)));
            assert!(action_allowed(TrayAction::Stop, Some(phase)));
        }
        for phase in [Phase::Finalizing, Phase::Transcribing] {
            assert!(!action_allowed(TrayAction::Start, Some(phase)));
            assert!(!action_allowed(TrayAction::PauseResume, Some(phase)));
            assert!(!action_allowed(TrayAction::Stop, Some(phase)));
        }
        assert!(action_allowed(TrayAction::Open, Some(Phase::Recording)));
        assert!(action_allowed(
            TrayAction::OpenLibrary,
            Some(Phase::Recording)
        ));
        assert!(action_allowed(TrayAction::Quit, Some(Phase::Recording)));
    }

    #[test]
    fn phase_status_is_localized() {
        assert_eq!(phase_label(None, Language::English), "Ready");
        assert_eq!(phase_label(None, Language::French), "Prêt");
        assert_eq!(
            phase_label(Some(Phase::Recording), Language::French),
            "Enregistrement"
        );
    }
}
