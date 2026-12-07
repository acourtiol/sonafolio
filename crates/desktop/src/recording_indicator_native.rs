//! Native window behavior for the floating recording indicator.
//!
//! The caller must create this window with `WindowKind::PopUp`, `focus: false`, and a
//! visible bounds. GPUI 0.3.14 supplies the topmost popup style on Windows and the
//! nonactivating, all-Spaces popup panel on macOS. Windows needs a small native adjustment
//! because GPUI's Windows message handler otherwise activates a window on click.

use gpui::Window;
use std::io;

/// Whether the window currently receives input at the operating-system level.
pub(super) fn is_foreground(window: &Window) -> bool {
    #[cfg(windows)]
    return windows::is_foreground(window);
    #[cfg(not(windows))]
    window.is_window_active()
}

/// Apply native behavior after the GPUI popup has been opened.
pub(super) fn configure(window: &mut Window, exclude_from_capture: bool) -> io::Result<()> {
    #[cfg(windows)]
    {
        windows::configure(window, exclude_from_capture)
    }

    #[cfg(target_os = "macos")]
    {
        let _ = window;
        if exclude_from_capture {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "macOS does not provide a supported public API to exclude this window from screen capture.",
            ));
        }
        Ok(())
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (window, exclude_from_capture);
        Ok(())
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use ::windows::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetForegroundWindow, GetWindowLongPtrW, HWND_TOPMOST, IsIconic,
            MA_NOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
            SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, WDA_EXCLUDEFROMCAPTURE,
            WDA_NONE, WM_MOUSEACTIVATE, WM_NCDESTROY, WS_EX_NOACTIVATE,
        },
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::c_void;

    const INDICATOR_SUBCLASS: usize = 1;

    fn hwnd(window: &Window) -> io::Result<HWND> {
        let handle = HasWindowHandle::window_handle(window).map_err(|error| {
            io::Error::other(format!("Could not get indicator window handle: {error}"))
        })?;
        match handle.as_raw() {
            RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut c_void)),
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "GPUI did not return a Win32 indicator window handle.",
            )),
        }
    }

    pub(super) fn is_foreground(window: &Window) -> bool {
        hwnd(window).is_ok_and(|handle| unsafe {
            !IsIconic(handle).as_bool() && handle == GetForegroundWindow()
        })
    }

    pub(super) fn configure(window: &mut Window, exclude_from_capture: bool) -> io::Result<()> {
        let hwnd = hwnd(window)?;
        unsafe {
            // WS_EX_NOACTIVATE alone is not enough here: pinned GPUI handles
            // WM_MOUSEACTIVATE by explicitly returning MA_ACTIVATE. The small WndProc shim
            // below overrides only that message and forwards every other message unchanged.
            let current_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let requested_style = current_style | WS_EX_NOACTIVATE.0 as isize;
            let previous_style = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, requested_style);
            if previous_style == 0 {
                return Err(io::Error::last_os_error());
            }

            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            )
            .map_err(io::Error::other)?;

            SetWindowDisplayAffinity(
                hwnd,
                if exclude_from_capture {
                    WDA_EXCLUDEFROMCAPTURE
                } else {
                    WDA_NONE
                },
            )
            .map_err(io::Error::other)?;

            if !SetWindowSubclass(hwnd, Some(indicator_window_proc), INDICATOR_SUBCLASS, 0)
                .as_bool()
            {
                return Err(io::Error::other(
                    "Could not install nonactivating recording controls.",
                ));
            }
        }
        Ok(())
    }
    unsafe extern "system" fn indicator_window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        subclass: usize,
        _: usize,
    ) -> LRESULT {
        if message == WM_MOUSEACTIVATE {
            return LRESULT(MA_NOACTIVATE as isize);
        }
        if message == WM_NCDESTROY {
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(indicator_window_proc), subclass) };
        }
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }
}
