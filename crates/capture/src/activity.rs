use std::io;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

/// OS-reported process identity for an active audio session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioActivity {
    pub pid: u32,
    /// An executable name or bundle identifier, when the OS can provide one.
    pub app_ids: Vec<String>,
}

pub type MicrophoneActivity = AudioActivity;

#[derive(Clone, Copy)]
enum Flow {
    Input,
    Output,
}

pub fn supports_microphone_activity() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// Read audio-session state without opening a device or reading any samples.
/// An error is an unknown state, and must not be used as evidence of silence.
pub fn microphone_activity() -> io::Result<Vec<MicrophoneActivity>> {
    activity(Flow::Input)
}

/// Read which processes have active playback streams without capturing any audio.
pub fn playback_activity() -> io::Result<Vec<AudioActivity>> {
    activity(Flow::Output)
}

/// Check that a PID still belongs to the audio app identified by a previous playback scan.
pub fn process_audio_identity_matches(_pid: u32, _expected: &str) -> io::Result<bool> {
    #[cfg(windows)]
    return windows::process_identity_matches(_pid, _expected);
    #[cfg(target_os = "macos")]
    return macos::process_identity_matches(_pid, _expected);
    #[cfg(not(any(windows, target_os = "macos")))]
    Ok(false)
}

fn activity(_flow: Flow) -> io::Result<Vec<AudioActivity>> {
    #[cfg(windows)]
    return windows::scan(_flow);
    #[cfg(target_os = "macos")]
    return macos::scan(_flow);
    #[cfg(not(any(windows, target_os = "macos")))]
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Audio-session activity is unavailable on this platform.",
    ))
}
