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
    /// Only a read against the specific meeting app can establish access.
    PerApplication,
    Unsupported,
}

#[cfg(any(test, target_os = "macos"))]
fn uses_per_app_permissions(major: isize, minor: isize) -> bool {
    (major, minor) >= (27, 3)
}

#[test]
fn scoped_access_starts_in_27_3() {
    assert!(!uses_per_app_permissions(27, 2));
    assert!(uses_per_app_permissions(27, 3));
    assert!(uses_per_app_permissions(28, 0));
}

#[cfg(target_os = "macos")]
pub(crate) fn per_app_permissions() -> bool {
    static SCOPED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let v = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
        uses_per_app_permissions(v.majorVersion, v.minorVersion)
    });
    *SCOPED
}

pub fn meeting_mute_access() -> MeetingMuteAccess {
    #[cfg(windows)]
    return MeetingMuteAccess::Available;
    #[cfg(target_os = "macos")]
    return if per_app_permissions() {
        MeetingMuteAccess::PerApplication
    } else if macos::trusted() {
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
    if !per_app_permissions() && macos::request_access() {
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
