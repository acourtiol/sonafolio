//! Read-only meeting-app soft-mute detection through macOS Accessibility.
//!
//! The scan reads only controls inside an accessibility toolbar or an explicitly identified
//! meeting-controls group. It never invokes an accessibility action or reads participant labels.

use objc2::rc::autoreleasepool;
use objc2_app_kit::NSRunningApplication;
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFGetTypeID, CFRetained, CFString, CFType,
};
use objc2_foundation::NSString;
use std::{
    collections::VecDeque,
    ffi::c_void,
    ptr::NonNull,
    time::{Duration, Instant},
};

use super::{MeetingAppMute, MeetingMicrophoneState};

type AXUIElementRef = *mut c_void;
type AXError = i32;

const TEAMS_APPS: &[&str] = &["com.microsoft.teams2", "com.microsoft.teams"];
const ZOOM_APPS: &[&str] = &["us.zoom.xos"];
const WEBEX_APPS: &[&str] = &["Cisco-Systems.Spark", "com.cisco.webexmeetingsapp"];
const MESSAGE_TIMEOUT_SECONDS: f32 = 0.12;
const SCAN_BUDGET: Duration = Duration::from_secs(5);
const MAX_APP_INSTANCES: usize = 8;
const MAX_WINDOWS_PER_APP: usize = 8;
const MAX_NODES_PER_WINDOW: usize = 240;
const MAX_DEPTH: usize = 18;
const MAX_CHILDREN_PER_NODE: usize = 192;
const MAX_LABEL_UTF16: isize = 256;

const AX_ERROR_SUCCESS: AXError = 0;
const AX_ERROR_INVALID_UI_ELEMENT: AXError = -25202;
const AX_ERROR_ATTRIBUTE_UNSUPPORTED: AXError = -25205;
const AX_ERROR_ACTION_UNSUPPORTED: AXError = -25206;
const AX_ERROR_NO_VALUE: AXError = -25212;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementGetTypeID() -> usize;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout: f32) -> AXError;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: *const c_void,
        value: *mut *const c_void,
    ) -> AXError;
    fn AXUIElementCopyActionNames(element: AXUIElementRef, names: *mut *const c_void) -> AXError;
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

pub(super) fn trusted() -> bool {
    // This non-prompting query is safe on app start and during periodic status refreshes.
    unsafe { AXIsProcessTrusted() != 0 }
}

pub(super) fn request_access() -> bool {
    // The framework exports this official option key as a CFStringRef.
    let key = unsafe { &*kAXTrustedCheckOptionPrompt.cast::<CFString>() };
    let value = CFBoolean::new(true);
    let options: CFRetained<CFDictionary<CFString, CFBoolean>> =
        CFDictionary::from_slices(&[key], &[value]);
    // Apple documents this option as the user-facing trust prompt. This function is called only
    // by the explicit Settings action; `trusted` and `read` never request access.
    unsafe { AXIsProcessTrustedWithOptions(CFRetained::as_ptr(&options).as_ptr().cast()) != 0 }
}

pub(super) fn read() -> Option<MeetingAppMute> {
    if !trusted() {
        return None;
    }
    autoreleasepool(|_| read_trusted())
}

fn read_trusted() -> Option<MeetingAppMute> {
    let deadline = Instant::now().checked_add(SCAN_BUDGET)?;
    let apps = running_meeting_apps()?;
    if apps.is_empty() {
        return None;
    }

    let mut confirmed = Vec::new();
    let mut uncertain = false;
    for (bundle_id, pid) in apps {
        if Instant::now() >= deadline {
            return None;
        }
        match inspect_application(pid, deadline) {
            Ok(Some(state)) => confirmed.push((bundle_id, state)),
            Ok(None) => {}
            Err(_) => uncertain = true,
        }
    }

    // A second meeting UI or a scan that could not complete means we cannot attribute one
    // trustworthy microphone state to the user.
    if uncertain || confirmed.len() != 1 {
        return None;
    }
    let (app, state) = confirmed.pop()?;
    Some(MeetingAppMute {
        app: display_app_name(&app).to_owned(),
        state,
    })
}

fn running_meeting_apps() -> Option<Vec<(String, u32)>> {
    let mut apps = Vec::new();
    for bundle_id in TEAMS_APPS.iter().chain(ZOOM_APPS).chain(WEBEX_APPS) {
        let bundle = NSString::from_str(bundle_id);
        for app in NSRunningApplication::runningApplicationsWithBundleIdentifier(&bundle).to_vec() {
            let Ok(pid @ 1..) = u32::try_from(app.processIdentifier()) else {
                continue;
            };
            apps.push(((*bundle_id).to_owned(), pid));
        }
    }
    apps.sort_by(|left, right| left.1.cmp(&right.1).then(left.0.cmp(&right.0)));
    (apps.len() <= MAX_APP_INSTANCES).then_some(apps)
}

fn display_app_name(bundle_id: &str) -> &'static str {
    if TEAMS_APPS.contains(&bundle_id) {
        "Microsoft Teams"
    } else if ZOOM_APPS.contains(&bundle_id) {
        "Zoom"
    } else {
        "Webex"
    }
}

fn inspect_application(
    pid: u32,
    deadline: Instant,
) -> Result<Option<MeetingMicrophoneState>, ScanFailure> {
    if Instant::now() >= deadline {
        return Err(ScanFailure::Limit);
    }
    let raw = unsafe { AXUIElementCreateApplication(pid as i32) };
    let app = take_cf(raw).ok_or(ScanFailure::Unreadable)?;
    let element = ax_element(&app).ok_or(ScanFailure::Unreadable)?;
    set_timeout(element, deadline)?;

    let windows = match copy_windows_attribute(element, deadline)? {
        Some(windows) => windows,
        None => return Ok(None),
    };
    let Ok(windows) = cf_array(windows) else {
        return Err(ScanFailure::Unreadable);
    };
    if windows.len() > MAX_WINDOWS_PER_APP {
        return Err(ScanFailure::Limit);
    }

    let mut meeting_windows = 0usize;
    let mut states = Vec::new();
    let mut has_unanchored_mic_control = false;
    for window in windows.iter() {
        if Instant::now() >= deadline {
            return Err(ScanFailure::Limit);
        }
        if CFGetTypeID(Some(&window)) != unsafe { AXUIElementGetTypeID() } {
            continue;
        }
        if ax_element(&window).is_none() {
            continue;
        }
        match inspect_window(&window, deadline)? {
            WindowSignals::None => {}
            WindowSignals::MicUnanchored => has_unanchored_mic_control = true,
            WindowSignals::Meeting {
                states: window_states,
            } => {
                meeting_windows += 1;
                if window_states.is_empty() {
                    return Err(ScanFailure::Unreadable);
                }
                for state in window_states {
                    push_unique(&mut states, state);
                }
            }
        }
    }

    if has_unanchored_mic_control || meeting_windows > 1 || states.len() > 1 {
        return Err(ScanFailure::Unreadable);
    }
    if meeting_windows == 0 {
        return Ok(None);
    }
    let Some(state) = states.into_iter().next() else {
        return Err(ScanFailure::Unreadable);
    };
    Ok(Some(state))
}

enum WindowSignals {
    None,
    MicUnanchored,
    Meeting { states: Vec<MeetingMicrophoneState> },
}

fn inspect_window(window: &CFType, deadline: Instant) -> Result<WindowSignals, ScanFailure> {
    let retained_window = unsafe { CFRetained::<CFType>::retain(NonNull::from(window)) };
    let mut queue = VecDeque::from([(retained_window, 0usize, false)]);
    let mut nodes = 0usize;
    let mut mic_states = Vec::new();
    let mut mic_conflict = false;
    let mut leave_action = false;
    let mut saw_mic_action = false;

    while let Some((node, depth, inherited_control_area)) = queue.pop_front() {
        if Instant::now() >= deadline || nodes >= MAX_NODES_PER_WINDOW || depth > MAX_DEPTH {
            return Err(ScanFailure::Limit);
        }
        nodes += 1;
        let Some(element) = ax_element(&node) else {
            continue;
        };
        set_timeout(element, deadline)?;
        let role = string_attribute(element, "AXRole", deadline)?;
        let Some(role) = role.as_deref() else {
            continue;
        };
        if skip_subtree_role(role) {
            continue;
        }

        let identifier = if role == "AXGroup" || (inherited_control_area && role == "AXButton") {
            string_attribute(element, "AXIdentifier", deadline)?
        } else {
            None
        };
        let in_control_area = inherited_control_area
            || role == "AXToolbar"
            || (role == "AXGroup" && is_meeting_controls_identifier(identifier.as_deref()));

        if in_control_area && role == "AXButton" {
            let labels = button_labels(element, identifier, deadline)?;
            let mic_matches = button_mic_actions(&labels);
            if !mic_matches.is_empty() {
                saw_mic_action = true;
                if !has_press_action(element, deadline)? {
                    mic_conflict = true;
                } else if mic_matches.len() == 1 {
                    for state in mic_matches {
                        push_unique(&mut mic_states, state);
                    }
                } else {
                    mic_conflict = true;
                }
            }
            if button_leaves_meeting(&labels) && has_press_action(element, deadline)? {
                leave_action = true;
            }
        }

        if role == "AXButton" {
            continue;
        }
        let children = match copy_attribute(element, "AXChildren", deadline)? {
            Some(children) => children,
            None => continue,
        };
        let Ok(children) = cf_array(children) else {
            return Err(ScanFailure::Unreadable);
        };
        if children.len() > MAX_CHILDREN_PER_NODE {
            return Err(ScanFailure::Limit);
        }
        for child in children.iter() {
            if CFGetTypeID(Some(&child)) == unsafe { AXUIElementGetTypeID() } {
                queue.push_back((child, depth + 1, in_control_area));
            }
        }
    }

    if !leave_action {
        return Ok(if saw_mic_action {
            WindowSignals::MicUnanchored
        } else {
            WindowSignals::None
        });
    }
    if mic_conflict || mic_states.is_empty() {
        return Ok(WindowSignals::Meeting { states: Vec::new() });
    }
    Ok(WindowSignals::Meeting { states: mic_states })
}

fn button_labels(
    element: AXUIElementRef,
    identifier: Option<String>,
    deadline: Instant,
) -> Result<Vec<String>, ScanFailure> {
    let mut labels = Vec::with_capacity(5);
    if let Some(identifier) = identifier {
        labels.push(identifier);
    }
    for attribute in ["AXTitle", "AXDescription", "AXHelp"] {
        if let Some(value) = string_attribute(element, attribute, deadline)? {
            labels.push(value);
        }
    }
    Ok(labels)
}

fn button_mic_actions(labels: &[String]) -> Vec<MeetingMicrophoneState> {
    let mic_context = labels.iter().any(|label| contains_mic_context(label));
    let mut states = Vec::new();
    for label in labels {
        if let Some(state) = microphone_action_state(label, mic_context) {
            push_unique(&mut states, state);
        }
    }
    states
}

fn push_unique(states: &mut Vec<MeetingMicrophoneState>, state: MeetingMicrophoneState) {
    if !states.contains(&state) {
        states.push(state);
    }
}

fn microphone_action_state(label: &str, mic_context: bool) -> Option<MeetingMicrophoneState> {
    let label = normalize_label(label);
    let live_actions = [
        "mute",
        "mute mic",
        "mute microphone",
        "mute audio",
        "mute me",
        "mute my audio",
        "mute my mic",
        "mute my microphone",
        "mute microphone me",
        "couper le micro",
        "couper mon micro",
        "couper mon microphone",
        "couper le son de mon micro",
        "couper le son de mon microphone",
        "désactiver le micro",
        "désactiver mon micro",
        "désactiver mon microphone",
        "désactiver le son de mon micro",
        "désactiver le son de mon microphone",
    ];
    let muted_actions = [
        "unmute",
        "unmute mic",
        "unmute microphone",
        "unmute audio",
        "unmute me",
        "unmute my audio",
        "unmute my mic",
        "unmute my microphone",
        "unmute microphone me",
        "activer le micro",
        "activer mon micro",
        "activer mon microphone",
        "activer le son de mon micro",
        "activer le son de mon microphone",
        "réactiver le micro",
        "réactiver mon micro",
        "réactiver mon microphone",
        "rétablir le son de mon micro",
        "rétablir le son de mon microphone",
    ];
    if live_actions.contains(&label.as_str()) && (mic_context || explicit_self_target(&label)) {
        Some(MeetingMicrophoneState::Live)
    } else if muted_actions.contains(&label.as_str())
        && (mic_context || explicit_self_target(&label))
    {
        Some(MeetingMicrophoneState::Muted)
    } else {
        None
    }
}

fn explicit_self_target(label: &str) -> bool {
    label.contains(" my ")
        || label.starts_with("mute me")
        || label.starts_with("unmute me")
        || label.contains(" mon ")
}

fn contains_mic_context(label: &str) -> bool {
    let label = normalize_label(label);
    label.contains("microphone")
        || label
            .split(|character: char| !character.is_alphanumeric())
            .any(|token| matches!(token, "mic" | "micro" | "audio"))
}

fn button_leaves_meeting(labels: &[String]) -> bool {
    labels.iter().any(|label| {
        matches!(
            normalize_label(label).as_str(),
            "leave"
                | "leave meeting"
                | "leave call"
                | "end call"
                | "end meeting"
                | "end meeting for all"
                | "quitter la réunion"
                | "quitter l'appel"
                | "quitter l’appel"
                | "terminer la réunion"
                | "terminer l'appel"
                | "terminer l’appel"
                | "sortir de la réunion"
        )
    })
}

fn is_meeting_controls_identifier(identifier: Option<&str>) -> bool {
    let Some(identifier) = identifier else {
        return false;
    };
    let identifier = normalize_label(identifier);
    identifier.contains("meeting") && identifier.contains("control")
        || identifier.contains("call") && identifier.contains("toolbar")
        || identifier == "meetingtoolbar"
}

fn skip_subtree_role(role: &str) -> bool {
    matches!(
        role,
        "AXList" | "AXTable" | "AXOutline" | "AXRow" | "AXCell" | "AXGrid"
    )
}

fn normalize_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn string_attribute(
    element: AXUIElementRef,
    name: &str,
    deadline: Instant,
) -> Result<Option<String>, ScanFailure> {
    let Some(value) = copy_attribute(element, name, deadline)? else {
        return Ok(None);
    };
    let Ok(value) = value.downcast::<CFString>() else {
        return Ok(None);
    };
    if value.length() > MAX_LABEL_UTF16 {
        return Ok(None);
    }
    Ok(Some(value.to_string()))
}

fn copy_attribute(
    element: AXUIElementRef,
    name: &str,
    deadline: Instant,
) -> Result<Option<CFRetained<CFType>>, ScanFailure> {
    if Instant::now() >= deadline {
        return Err(ScanFailure::Limit);
    }
    let attribute = CFString::from_str(name);
    let mut raw = std::ptr::null();
    let status = unsafe {
        AXUIElementCopyAttributeValue(
            element,
            CFRetained::as_ptr(&attribute).as_ptr().cast(),
            &mut raw,
        )
    };
    let owned = take_cf(raw.cast_mut());
    match status {
        AX_ERROR_SUCCESS => Ok(owned),
        AX_ERROR_ATTRIBUTE_UNSUPPORTED | AX_ERROR_NO_VALUE => Ok(None),
        AX_ERROR_INVALID_UI_ELEMENT => Err(ScanFailure::Stale),
        _ => Err(ScanFailure::Unreadable),
    }
}

fn copy_windows_attribute(
    element: AXUIElementRef,
    deadline: Instant,
) -> Result<Option<CFRetained<CFType>>, ScanFailure> {
    if Instant::now() >= deadline {
        return Err(ScanFailure::Limit);
    }
    let attribute = CFString::from_str("AXWindows");
    let mut raw = std::ptr::null();
    let status = unsafe {
        AXUIElementCopyAttributeValue(
            element,
            CFRetained::as_ptr(&attribute).as_ptr().cast(),
            &mut raw,
        )
    };
    let owned = take_cf(raw.cast_mut());
    match status {
        AX_ERROR_SUCCESS => Ok(owned),
        AX_ERROR_NO_VALUE => Ok(None),
        AX_ERROR_INVALID_UI_ELEMENT => Err(ScanFailure::Stale),
        // A running application that does not support AXWindows is unreadable, not proof it has
        // no meeting window.
        _ => Err(ScanFailure::Unreadable),
    }
}

fn has_press_action(element: AXUIElementRef, deadline: Instant) -> Result<bool, ScanFailure> {
    if Instant::now() >= deadline {
        return Err(ScanFailure::Limit);
    }
    let mut raw = std::ptr::null();
    let status = unsafe { AXUIElementCopyActionNames(element, &mut raw) };
    let actions = take_cf(raw.cast_mut());
    match status {
        AX_ERROR_SUCCESS => {}
        AX_ERROR_ACTION_UNSUPPORTED | AX_ERROR_INVALID_UI_ELEMENT => return Ok(false),
        _ => return Err(ScanFailure::Unreadable),
    }
    let Some(actions) = actions else {
        return Ok(false);
    };
    let Ok(actions) = cf_array(actions) else {
        return Err(ScanFailure::Unreadable);
    };
    for action in actions.iter() {
        if let Some(action) = action.downcast_ref::<CFString>()
            && action.to_string() == "AXPress"
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn set_timeout(element: AXUIElementRef, deadline: Instant) -> Result<(), ScanFailure> {
    if Instant::now() >= deadline {
        return Err(ScanFailure::Limit);
    }
    match unsafe { AXUIElementSetMessagingTimeout(element, MESSAGE_TIMEOUT_SECONDS) } {
        AX_ERROR_SUCCESS => Ok(()),
        AX_ERROR_INVALID_UI_ELEMENT => Err(ScanFailure::Stale),
        _ => Err(ScanFailure::Unreadable),
    }
}

fn ax_element(value: &CFType) -> Option<AXUIElementRef> {
    (CFGetTypeID(Some(value)) == unsafe { AXUIElementGetTypeID() })
        .then(|| (value as *const CFType).cast_mut().cast())
}

fn take_cf(raw: *mut c_void) -> Option<CFRetained<CFType>> {
    let raw = NonNull::<CFType>::new(raw.cast())?;
    // AX Copy/Create APIs follow Core Foundation +1 ownership.
    Some(unsafe { CFRetained::from_raw(raw) })
}

fn cf_array(value: CFRetained<CFType>) -> Result<CFRetained<CFArray<CFType>>, ()> {
    let array = value.downcast::<CFArray>().map_err(|_| ())?;
    // Validate the container type; each item stays a generic CFType until checked as an AX element.
    Ok(unsafe { CFRetained::cast_unchecked(array) })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanFailure {
    Stale,
    Unreadable,
    Limit,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_action_labels_map_to_the_action_not_a_state_label() {
        assert_eq!(
            microphone_action_state("Mute my audio", false),
            Some(MeetingMicrophoneState::Live)
        );
        assert_eq!(
            microphone_action_state("Unmute microphone", false),
            Some(MeetingMicrophoneState::Muted)
        );
        assert_eq!(
            microphone_action_state("Désactiver le micro", false),
            Some(MeetingMicrophoneState::Live)
        );
        assert_eq!(
            microphone_action_state("Réactiver mon micro", false),
            Some(MeetingMicrophoneState::Muted)
        );
        assert_eq!(microphone_action_state("Muted", true), None);
        assert_eq!(microphone_action_state("Microphone is off", true), None);
        assert_eq!(microphone_action_state("Mute", false), None);
        assert_eq!(
            microphone_action_state("Mute", true),
            Some(MeetingMicrophoneState::Live)
        );
    }

    #[test]
    fn meeting_anchor_uses_exact_leave_actions() {
        assert!(button_leaves_meeting(&["Leave meeting".into()]));
        assert!(button_leaves_meeting(&["Quitter la réunion".into()]));
        assert!(!button_leaves_meeting(&["People".into()]));
        assert!(!button_leaves_meeting(&["You are muted".into()]));
    }

    #[test]
    fn meeting_controls_group_identifiers_are_narrow() {
        assert!(is_meeting_controls_identifier(Some("meeting-controls")));
        assert!(is_meeting_controls_identifier(Some("call-toolbar")));
        assert!(!is_meeting_controls_identifier(Some("people-panel")));
        assert!(!is_meeting_controls_identifier(None));
    }

    #[test]
    fn app_names_are_user_facing_while_bundle_matches_remain_exact() {
        assert_eq!(display_app_name("com.microsoft.teams2"), "Microsoft Teams");
        assert_eq!(display_app_name("us.zoom.xos"), "Zoom");
        assert_eq!(display_app_name("Cisco-Systems.Spark"), "Webex");
        assert_eq!(display_app_name("com.cisco.webexmeetingsapp"), "Webex");
    }
}
