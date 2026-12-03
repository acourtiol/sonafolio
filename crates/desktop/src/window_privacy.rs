//! Platform support for excluding LocalScribe windows from OS screen capture.
//!
//! Windows implements this with `SetWindowDisplayAffinity` on the top-level window.
//! macOS intentionally reports no support: Apple's current AppKit documentation says
//! `NSWindowSharingNone` is a legacy value that macOS no longer uses and explicitly says
//! not to use it to hide content from capture. ScreenCaptureKit exclusion filters only
//! affect captures created by the process using that API, not third-party screen sharing.

use gpui::Window;
use std::io;

/// Whether this build has a supported OS mechanism for hiding an app window from capture.
pub(super) fn available() -> bool {
    cfg!(windows)
}

/// Apply or clear the operating-system capture exclusion for a top-level GPUI window.
pub(super) fn apply(window: &Window, exclude: bool) -> io::Result<()> {
    #[cfg(windows)]
    {
        windows::apply(window, exclude)
    }

    #[cfg(not(windows))]
    {
        let _ = window;
        if exclude {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "This platform does not provide a supported API to exclude app windows from screen capture.",
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use ::windows::Win32::Foundation::HWND;
    use ::windows::Win32::UI::WindowsAndMessaging::{
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::c_void;

    fn hwnd(window: &Window) -> io::Result<HWND> {
        let handle = HasWindowHandle::window_handle(window).map_err(|error| {
            io::Error::other(format!("Could not get app window handle: {error}"))
        })?;
        match handle.as_raw() {
            RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut c_void)),
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "GPUI did not return a Win32 app window handle.",
            )),
        }
    }

    pub(super) fn apply(window: &Window, exclude: bool) -> io::Result<()> {
        let affinity = if exclude {
            WDA_EXCLUDEFROMCAPTURE
        } else {
            WDA_NONE
        };
        // Windows documents this for top-level windows owned by this process. LocalScribe
        // applies it after GPUI creates each app window. Windows 11 supports the exclusion
        // value; errors are propagated so callers can report when the OS rejects a handle.
        unsafe { SetWindowDisplayAffinity(hwnd(window)?, affinity) }.map_err(io::Error::other)
    }
}
