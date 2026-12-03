#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(test, target_os = "macos"))]
mod macos_labels;
#[cfg(windows)]
mod windows;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeetingMicrophoneState {
    Muted,
    Live,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeetingAppMute {
    pub app: String,
    pub state: MeetingMicrophoneState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeetingMuteAccess {
    Available,
    PermissionRequired,
    Unsupported,
}

pub fn meeting_mute_access() -> MeetingMuteAccess {
    #[cfg(windows)]
    return MeetingMuteAccess::Available;
    #[cfg(target_os = "macos")]
    return if macos::trusted() {
        MeetingMuteAccess::Available
    } else {
        MeetingMuteAccess::PermissionRequired
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    MeetingMuteAccess::Unsupported
}

/// Request access after the user selects the Accessibility control in Settings.
pub fn request_meeting_mute_access() -> MeetingMuteAccess {
    #[cfg(target_os = "macos")]
    if macos::request_access() {
        return MeetingMuteAccess::Available;
    }
    meeting_mute_access()
}

/// Read an app's software-mute signal. An absent or uncertain reading is unknown.
/// This query never changes either microphone or reads audio samples.
pub fn meeting_app_mute() -> Option<MeetingAppMute> {
    #[cfg(windows)]
    return windows::read();
    #[cfg(target_os = "macos")]
    return macos::read();
    #[cfg(not(any(windows, target_os = "macos")))]
    None
}
