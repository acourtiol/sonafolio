//! System tray/menu-bar status and quick recording actions.
//!
//! `tray-icon` requires its native UI thread on Windows and macOS. Keep this value inside the
//! GPUI `Reader` and call `new`, `set_state`, and `drain_actions` on that UI thread.

use crate::appearance::Language;
use sonafolio_recorder::Phase;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    not(any(test, target_os = "windows", target_os = "macos")),
    allow(dead_code)
)]
pub(super) enum TrayAction {
    Open,
    Companion,
    Start,
    Microphone,
    PauseResume,
    Stop,
    OpenLibrary,
    Quit,
    Native(usize),
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod native {
    use super::{Language, Phase, TrayAction, action_allowed, phase_label};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    #[cfg(windows)]
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

    // Keep the native menu attached for the lifetime of the status item.
    // AppKit handles tracking in the current Space, including fullscreen.
    #[cfg(target_os = "macos")]
    struct TrayIcon {
        item: objc2::rc::Retained<objc2_app_kit::NSStatusItem>,
        button: objc2::rc::Retained<objc2_app_kit::NSStatusBarButton>,
        _menu: Menu,
    }
    #[cfg(target_os = "macos")]
    impl TrayIcon {
        fn new(menu: Menu) -> Result<Self, String> {
            use tray_icon::menu::ContextMenu;
            let mtm = objc2::MainThreadMarker::new().ok_or("Status menu requires main thread")?;
            let bar = objc2_app_kit::NSStatusBar::systemStatusBar();
            let item = bar.statusItemWithLength(objc2_app_kit::NSVariableStatusItemLength);
            let Some(button) = item.button(mtm) else {
                bar.removeStatusItem(&item);
                return Err("Missing macOS status button".into());
            };
            // muda lends an NSMenu owned by menu. It stays alive in Self.
            let native = unsafe { &*menu.ns_menu().cast::<objc2_app_kit::NSMenu>() };
            item.setMenu(Some(native));
            // AppKit routes secondary clicks to the button's contextual menu.
            // SAFETY: both references use the same live NSMenu on the main thread.
            unsafe { button.setMenu(Some(native)) };

            Ok(Self {
                item,
                button,
                _menu: menu,
            })
        }
        fn update_icon(&self, phase: Option<Phase>) {
            use image::ImageEncoder;
            use objc2::AnyThread;
            use objc2_app_kit::NSImage;
            use objc2_foundation::{NSData, NSSize};
            let mut data = Vec::new();
            if image::codecs::png::PngEncoder::new(&mut data)
                .write_image(&icon_pixels(phase), 22, 22, image::ExtendedColorType::Rgba8)
                .is_ok()
                && let Some(image) =
                    NSImage::initWithData(NSImage::alloc(), &NSData::from_vec(data))
            {
                image.setSize(NSSize::new(18., 18.));
                image.setTemplate(true);
                self.button.setImage(Some(&image));
            }
        }
    }
    #[cfg(target_os = "macos")]
    impl Drop for TrayIcon {
        fn drop(&mut self) {
            // SAFETY: detach both menus before dropping the owning Menu.
            unsafe { self.button.setMenu(None) };
            self.item.setMenu(None);
            objc2_app_kit::NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
        }
    }
    #[cfg(windows)]
    use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

    const OPEN: &str = "sonafolio.tray.open";
    const COMPANION: &str = "sonafolio.tray.companion";
    const START: &str = "sonafolio.tray.start";
    const MICROPHONE: &str = "sonafolio.tray.microphone";
    const PAUSE_RESUME: &str = "sonafolio.tray.pause_resume";
    const STOP: &str = "sonafolio.tray.stop";
    const OPEN_LIBRARY: &str = "sonafolio.tray.open_library";
    const QUIT: &str = "sonafolio.tray.quit";

    type TrayState = (Option<Phase>, Option<bool>, Language, Option<u64>);
    pub struct StatusTray {
        _icon: TrayIcon,
        state: Option<TrayState>,
        status: MenuItem,
        open: MenuItem,
        companion: MenuItem,
        start: MenuItem,
        microphone: MenuItem,
        pause_resume: MenuItem,
        open_library: MenuItem,
        quit: MenuItem,
        stop: MenuItem,
    }

    impl StatusTray {
        pub fn can_hide_window(&self) -> bool {
            #[cfg(windows)]
            {
                let (phase, _, locale, _) =
                    self.state.unwrap_or((None, None, Language::ENGLISH, None));
                self._icon
                    .set_tooltip(Some(format!("Sonafolio: {}", phase_label(phase, locale))))
                    .is_ok()
            }
            #[cfg(not(windows))]
            {
                true
            }
        }

        pub fn new() -> Result<Self, String> {
            let status =
                MenuItem::with_id("sonafolio.tray.status", "Sonafolio: Ready", false, None);
            let open = MenuItem::with_id(OPEN, "Open Sonafolio", true, None);
            let companion = MenuItem::with_id(COMPANION, "Meeting companion", true, None);
            let start = MenuItem::with_id(START, "Start recording", true, None);
            let microphone = MenuItem::with_id(MICROPHONE, "Mute microphone", false, None);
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
                &companion,
                &start,
                &microphone,
                &pause_resume,
                &stop,
                &separator_two,
                &open_library,
                &quit,
            ])
            .map_err(|error| format!("Could not create the status menu: {error}"))?;
            #[cfg(target_os = "macos")]
            let tray = TrayIcon::new(menu)?;
            #[cfg(windows)]
            let tray = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_icon(Icon::from_rgba(icon_pixels(None), 22, 22).map_err(|e| e.to_string())?)
                .with_menu_on_left_click(false)
                .build()
                .map_err(|e| e.to_string())?;
            let mut tray = Self {
                _icon: tray,
                state: None,
                status,
                open,
                companion,
                start,
                microphone,
                pause_resume,
                stop,
                open_library,
                quit,
            };
            tray.set_state(None, None, Language::ENGLISH, None);
            Ok(tray)
        }

        pub fn set_state(
            &mut self,
            phase: Option<Phase>,
            muted: Option<bool>,
            locale: Language,
            elapsed: Option<u64>,
        ) {
            if self.state == Some((phase, muted, locale, elapsed)) {
                return;
            }
            let previous = self.state;
            let previous_phase = self.state.map(|(phase, _, _, _)| phase);
            self.state = Some((phase, muted, locale, elapsed));
            let clock = elapsed
                .map(|s| format!(", {}:{:02}", s / 60, s % 60))
                .unwrap_or_default();
            self.status
                .set_text(format!("Sonafolio: {}{clock}", phase_label(phase, locale)));
            if previous.is_some_and(|(p, m, l, _)| (p, m, l) == (phase, muted, locale)) {
                return;
            }
            self.open.set_text(locale.text("tray-open-sonafolio"));
            self.companion.set_text(locale.text("companion-title"));
            self.start.set_text(locale.text("tray-start-recording"));
            self.microphone
                .set_text(crate::recording_indicator::microphone_button(
                    muted.unwrap_or(false),
                    locale,
                ));
            self.microphone.set_enabled(muted.is_some());
            self.pause_resume
                .set_text(locale.text(if phase == Some(Phase::Paused) {
                    "tray-resume-recording"
                } else {
                    "tray-pause-recording"
                }));
            self.stop.set_text(locale.text("tray-stop-recording"));
            self.open_library
                .set_text(locale.text("tray-open-recordings-library"));
            self.quit.set_text(locale.text("tray-quit-sonafolio"));

            self.start
                .set_enabled(action_allowed(TrayAction::Start, phase));
            self.pause_resume
                .set_enabled(action_allowed(TrayAction::PauseResume, phase));
            self.stop
                .set_enabled(action_allowed(TrayAction::Stop, phase));

            let tooltip = format!("Sonafolio: {}", phase_label(phase, locale));
            #[cfg(target_os = "macos")]
            {
                self._icon
                    .button
                    .setToolTip(Some(&objc2_foundation::NSString::from_str(&tooltip)));
                if previous_phase != Some(phase) {
                    self._icon.update_icon(phase);
                }
            }
            #[cfg(windows)]
            {
                let _ = self._icon.set_tooltip(Some(tooltip));
                if previous_phase != Some(phase)
                    && let Ok(icon) = Icon::from_rgba(icon_pixels(phase), 22, 22)
                {
                    let _ = self._icon.set_icon(Some(icon));
                }
            }
        }

        pub fn drain_actions(&mut self) -> Vec<TrayAction> {
            let (phase, muted, _, _) = self.state.unwrap_or((None, None, Language::ENGLISH, None));
            let mut actions = Vec::new();
            #[cfg(windows)]
            while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                if matches!(event, TrayIconEvent::Click { ref id, button: MouseButton::Left, button_state: MouseButtonState::Up, .. } if id == self._icon.id())
                {
                    actions.push(TrayAction::Open);
                }
            }
            actions.extend(drain_menu_actions(phase, muted));
            actions
        }
    }

    pub fn drain_menu_actions(phase: Option<Phase>, muted: Option<bool>) -> Vec<TrayAction> {
        let mut actions = Vec::new();
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if let Some(action) = super::native_menu_action(event.id().as_ref()) {
                actions.push(action);
                continue;
            }
            let action = match event.id().as_ref() {
                OPEN => Some(TrayAction::Open),
                COMPANION => Some(TrayAction::Companion),
                START => Some(TrayAction::Start),
                MICROPHONE if muted.is_some() => Some(TrayAction::Microphone),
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

    fn icon_pixels(phase: Option<Phase>) -> Vec<u8> {
        const MASK: &[u8; 22 * 22] = include_bytes!("../../../assets/brand/tray-22.alpha");
        #[cfg(target_os = "windows")]
        let color = match phase {
            Some(Phase::Recording) => [245, 162, 127],
            Some(Phase::Paused) => [228, 185, 105],
            Some(Phase::Finalizing | Phase::Transcribing) => [150, 178, 210],
            None => [168, 180, 203],
        };
        #[cfg(target_os = "macos")]
        let color = [0, 0, 0];
        let mut pixels = Vec::with_capacity(MASK.len() * 4);
        for alpha in MASK {
            pixels.extend_from_slice(&[color[0], color[1], color[2], *alpha]);
        }
        #[cfg(target_os = "macos")]
        if let Some(phase) = phase {
            let shape = match phase {
                Phase::Recording => [0b01110, 0b11111, 0b11111, 0b11111, 0b01110],
                Phase::Paused => [0b11011; 5],
                Phase::Finalizing | Phase::Transcribing => {
                    [0b11111, 0b01010, 0b00100, 0b01010, 0b11111]
                }
            };
            // A transparent outline separates the status shape from the template mark.
            for y in 14..21 {
                for x in 14..21 {
                    let visible = (15..20).contains(&x)
                        && (15..20).contains(&y)
                        && shape[y - 15] & (1 << (19 - x)) != 0;
                    pixels[(y * 22 + x) * 4 + 3] = if visible { 255 } else { 0 };
                }
            }
        }
        pixels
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

        pub fn set_state(
            &mut self,
            _: Option<Phase>,
            _: Option<bool>,
            _: Language,
            _: Option<u64>,
        ) {
        }

        pub fn drain_actions(&mut self) -> Vec<TrayAction> {
            Vec::new()
        }
    }

    pub fn drain_menu_actions(_: Option<Phase>, _: Option<bool>) -> Vec<TrayAction> {
        Vec::new()
    }
}

pub(super) use native::StatusTray;

pub(super) fn drain_menu_actions(phase: Option<Phase>, muted: Option<bool>) -> Vec<TrayAction> {
    native::drain_menu_actions(phase, muted)
}

#[cfg(any(test, target_os = "windows", target_os = "macos"))]
fn phase_label(phase: Option<Phase>, locale: Language) -> &'static str {
    locale.text(match phase {
        None => "tray-status-ready",
        Some(Phase::Recording) => "tray-status-recording",
        Some(Phase::Paused) => "tray-status-paused",
        Some(Phase::Finalizing) => "tray-status-finalizing",
        Some(Phase::Transcribing) => "tray-status-transcribing",
    })
}

#[cfg(any(test, target_os = "windows", target_os = "macos"))]
fn action_allowed(action: TrayAction, phase: Option<Phase>) -> bool {
    match action {
        TrayAction::Start => phase.is_none(),
        TrayAction::Microphone => phase == Some(Phase::Recording),
        TrayAction::PauseResume | TrayAction::Stop => {
            matches!(phase, Some(Phase::Recording | Phase::Paused))
        }
        TrayAction::Open | TrayAction::Companion | TrayAction::OpenLibrary | TrayAction::Quit => {
            true
        }
        TrayAction::Native(_) => true,
    }
}

#[cfg(any(test, target_os = "windows", target_os = "macos"))]
fn native_menu_action(id: &str) -> Option<TrayAction> {
    let index = id.strip_prefix("sonafolio.native.")?.parse().ok()?;
    Some(TrayAction::Native(index))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_enablement_tracks_recording_lifecycle() {
        assert!(action_allowed(TrayAction::Start, None));
        assert!(action_allowed(TrayAction::Companion, None));
        assert!(action_allowed(
            TrayAction::Microphone,
            Some(Phase::Recording)
        ));
        assert!(!action_allowed(TrayAction::Microphone, Some(Phase::Paused)));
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
        assert_eq!(phase_label(None, Language::ENGLISH), "Ready");
        assert_eq!(phase_label(None, Language::FRENCH), "Prêt");
        assert_eq!(
            phase_label(Some(Phase::Recording), Language::FRENCH),
            "Enregistrement"
        );
    }

    #[test]
    fn native_menu_events_decode_only_stable_menu_ids() {
        assert_eq!(
            native_menu_action("sonafolio.native.0"),
            Some(TrayAction::Native(0))
        );
        assert_eq!(
            native_menu_action("sonafolio.native.27"),
            Some(TrayAction::Native(27))
        );
        assert_eq!(native_menu_action("sonafolio.native.-1"), None);
        assert_eq!(native_menu_action("sonafolio.tray.quit"), None);
        assert_eq!(native_menu_action("sonafolio.native.invalid"), None);
    }
}
