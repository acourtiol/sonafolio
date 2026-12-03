use std::time::{Duration, Instant};

use windows::Win32::{
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
    System::Variant::VARIANT,
    UI::Accessibility::{
        CUIAutomation8, IUIAutomation2, IUIAutomationElementArray, TreeScope_Children,
        TreeScope_Descendants, UIA_ButtonControlTypeId, UIA_ClassNamePropertyId,
        UIA_ControlTypePropertyId,
    },
};

use super::{MeetingAppMute, MeetingMicrophoneState};

const SHELL_TRAY_CLASS: &str = "Shell_TrayWnd";
const UIA_CONNECTION_TIMEOUT_MS: u32 = 300;
const UIA_TRANSACTION_TIMEOUT_MS: u32 = 400;
const SCAN_BUDGET: Duration = Duration::from_secs(3);
const MAX_TRAY_BUTTONS: i32 = 128;

/// Read the Windows 11 taskbar microphone status without invoking any UIA action.
/// All errors and conflicting tray readings fail closed as unknown (`None`).
pub(super) fn read() -> Option<MeetingAppMute> {
    let _apartment = ComApartment::initialize().ok()?;
    let deadline = Instant::now().checked_add(SCAN_BUDGET)?;

    let automation = initialize_automation().ok()?;
    let root = unsafe { automation.GetRootElement() }.ok()?;
    let tray_class = VARIANT::from(SHELL_TRAY_CLASS);
    let tray_condition = unsafe {
        automation
            .CreatePropertyCondition(UIA_ClassNamePropertyId, &tray_class)
            .ok()?
    };
    if Instant::now() >= deadline {
        return None;
    }
    let tray = unsafe { root.FindFirst(TreeScope_Children, &tray_condition) }.ok()?;

    let button_type = VARIANT::from(UIA_ButtonControlTypeId.0);
    let button_condition = unsafe {
        automation
            .CreatePropertyCondition(UIA_ControlTypePropertyId, &button_type)
            .ok()?
    };
    if Instant::now() >= deadline {
        return None;
    }
    let buttons = unsafe { tray.FindAll(TreeScope_Descendants, &button_condition) }.ok()?;
    read_buttons(&buttons, deadline)
}

fn initialize_automation() -> windows::core::Result<IUIAutomation2> {
    // Keep the COM object on its calling worker. CUIAutomation8 implements the timeout interface.
    unsafe {
        let automation: IUIAutomation2 =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        automation.SetConnectionTimeout(UIA_CONNECTION_TIMEOUT_MS)?;
        automation.SetTransactionTimeout(UIA_TRANSACTION_TIMEOUT_MS)?;
        Ok(automation)
    }
}

fn read_buttons(buttons: &IUIAutomationElementArray, deadline: Instant) -> Option<MeetingAppMute> {
    let count = unsafe { buttons.Length() }.ok()?;
    if !(0..=MAX_TRAY_BUTTONS).contains(&count) {
        return None;
    }

    let mut found = None;
    for index in 0..count {
        if Instant::now() >= deadline {
            return None;
        }
        // UIA elements can become invalid while the tray refreshes. The .NET implementation
        // catches each individual button read and continues so one stale icon cannot mask the
        // microphone button.
        let button = match unsafe { buttons.GetElement(index) } {
            Ok(button) => button,
            Err(_) => continue,
        };
        if Instant::now() >= deadline {
            return None;
        }
        let name = match unsafe { button.CurrentName() } {
            Ok(name) => name,
            Err(_) => continue,
        };
        let name = String::from_utf16_lossy(&name);
        if let Some(reading) = parse_tray_name(&name)
            && !merge_reading(&mut found, reading)
        {
            return None;
        }
    }
    found
}

fn parse_tray_name(name: &str) -> Option<MeetingAppMute> {
    // Captured strings from the Windows 11 taskbar are documented in
    // docs/plans/evidence/uia-dump-20260711-091553.txt and the adjacent muted/live dumps.
    // The French prefixes come from MicrophoneMutedPrefix and MicrophoneUnmutedPrefix
    // in the Windows Client Core taskbar resources. The shell can use a nonbreaking space.
    let (label, app) = name.lines().next()?.split_once(':')?;
    let label = label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let state = match label.as_str() {
        "microphone muted" | "microphone muet" => MeetingMicrophoneState::Muted,
        "microphone unmuted" | "microphone son activé" => MeetingMicrophoneState::Live,
        _ => return None,
    };
    let app = app.trim();
    if app.is_empty() {
        return None;
    }
    Some(MeetingAppMute {
        app: app.to_owned(),
        state,
    })
}

fn merge_reading(found: &mut Option<MeetingAppMute>, next: MeetingAppMute) -> bool {
    match found {
        None => *found = Some(next),
        Some(previous)
            if previous.state == next.state && previous.app.eq_ignore_ascii_case(&next.app) =>
        {
            // Some tray versions expose a duplicate UIA element. Identical readings are safe.
        }
        Some(_) => return false,
    }
    true
}

struct ComApartment;

impl ComApartment {
    fn initialize() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // The automation tree, conditions, and element references are locals created after this
        // guard, so Rust drops all of them before releasing this per-call COM initialization.
        unsafe { CoUninitialize() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_client_can_configure_the_bounded_automation_interface() {
        let _apartment = ComApartment::initialize().unwrap();
        initialize_automation().unwrap();
    }

    #[test]
    fn parses_only_the_evidenced_first_line() {
        assert_eq!(
            parse_tray_name(
                "Microphone Muted: Webex\r\nTo toggle mute button, press Win+Alt+K.\n\nApps using your microphone:\nWebex"
            ),
            Some(MeetingAppMute {
                app: "Webex".into(),
                state: MeetingMicrophoneState::Muted,
            })
        );
        assert_eq!(
            parse_tray_name("Microphone Unmuted: Webex\nApps using your microphone:\nWebex"),
            Some(MeetingAppMute {
                app: "Webex".into(),
                state: MeetingMicrophoneState::Live,
            })
        );
    }

    #[test]
    fn reads_the_french_shell_prefixes_with_localized_spacing() {
        assert_eq!(
            parse_tray_name("Microphone Muet : Webex\r\nApplications utilisant votre microphone :"),
            Some(MeetingAppMute {
                app: "Webex".into(),
                state: MeetingMicrophoneState::Muted,
            })
        );
        assert_eq!(
            parse_tray_name("Microphone\u{a0}Son activé\u{a0}: Microsoft Teams"),
            Some(MeetingAppMute {
                app: "Microsoft Teams".into(),
                state: MeetingMicrophoneState::Live,
            })
        );
    }

    #[test]
    fn absent_or_unrecognized_text_is_unknown() {
        for value in [
            "",
            "Microphone Muted: ",
            "Microphone Unmuted:   ",
            "Privacy Location in use by:\nWebex",
            "Microphone is muted: Webex",
            "Microphone désactivé : Webex",
            "Microphone utilisé par : Webex",
        ] {
            assert_eq!(parse_tray_name(value), None, "{value:?}");
        }
    }

    #[test]
    fn duplicate_consistent_elements_are_accepted_but_conflicts_fail_closed() {
        let live = MeetingAppMute {
            app: "Webex".into(),
            state: MeetingMicrophoneState::Live,
        };
        let mut found = None;
        assert!(merge_reading(&mut found, live.clone()));
        assert!(merge_reading(
            &mut found,
            MeetingAppMute {
                app: "webex".into(),
                state: MeetingMicrophoneState::Live,
            }
        ));
        assert!(!merge_reading(
            &mut found,
            MeetingAppMute {
                app: "Webex".into(),
                state: MeetingMicrophoneState::Muted,
            }
        ));
        assert_eq!(found, Some(live));
    }

    #[test]
    #[ignore = "read-only UI Automation smoke against the local Windows taskbar"]
    fn native_taskbar_read_is_bounded_and_never_acts_on_the_tray() {
        let started = Instant::now();
        if let Some(reading) = read() {
            assert!(!reading.app.trim().is_empty());
        }
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
