use crate::{
    Reader,
    appearance::language,
    recording,
    status_tray::{StatusTray, TrayAction},
};
use gpui::{AnyWindowHandle, App, Context, Window};
use localscribe_recorder::Phase;
use std::time::Duration;

impl Reader {
    pub(super) fn install_system_tray(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reader = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            reader
                .update(cx, |reader, cx| {
                    if reader.onboarding.is_some() && !cfg!(windows) {
                        return true;
                    }
                    if reader.app_updates.applying() {
                        return false;
                    }
                    if reader
                        .system_tray
                        .as_ref()
                        .is_some_and(StatusTray::can_hide_window)
                    {
                        #[cfg(windows)]
                        if hide_windows_window(window) {
                            return false;
                        }
                        window.minimize_window();
                        return false;
                    }
                    let can_close = reader.request_application_quit(cx);
                    if can_close {
                        reader.clear_meeting_notice(cx);
                    }
                    can_close
                })
                .unwrap_or(true)
        });
        cx.observe_window_activation(window, |reader, window, cx| {
            if window.is_window_active() && reader.recording_indicator.compact_is_open() {
                reader.expand_recording_console(cx);
            }
        })
        .detach();

        self.system_tray = StatusTray::new().ok();
        let handle = window.window_handle();
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let result = reader.update(cx, |reader, cx| {
                    if reader.quit_after_saving {
                        if reader.request_application_quit(cx) {
                            cx.quit();
                        }
                        return;
                    }
                    reader.poll_system_tray(handle, cx);
                });
                if result.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn poll_system_tray(&mut self, handle: AnyWindowHandle, cx: &mut Context<Self>) {
        let phase = self
            .recording
            .active
            .as_ref()
            .map(|recording| recording.progress().phase);
        let phase = phase.or(self
            .recording
            .busy_with_audio()
            .then_some(Phase::Finalizing));
        let Some(tray) = &mut self.system_tray else {
            return;
        };
        tray.set_state(phase, language(cx));
        for action in tray.drain_actions() {
            match action {
                TrayAction::Open => {
                    self.expand_recording_console(cx);
                    activate_main_window(handle, cx);
                }
                TrayAction::Start => {
                    activate_main_window(handle, cx);
                    if self.onboarding.is_none()
                        && !self.settings_open
                        && self.trash_target.is_none()
                        && !self.collection_export_running()
                        && !self.recording.busy_with_audio()
                    {
                        self.show_recording_setup(cx);
                    }
                }
                TrayAction::PauseResume => {
                    if self.recording.has_recording_controls() {
                        self.pause_or_resume(cx);
                    }
                }
                TrayAction::Stop => self.stop_recording(cx),
                TrayAction::OpenLibrary => {
                    if let Some(path) = self
                        .recording
                        .library
                        .clone()
                        .or_else(|| recording::fallback_library(self.local_recordings_path()))
                        .filter(|path| path.is_dir())
                    {
                        cx.reveal_path(&path);
                    } else {
                        activate_main_window(handle, cx);
                    }
                }
                TrayAction::Quit => {
                    if self.request_application_quit(cx) {
                        cx.quit();
                    } else if !self.quit_after_saving {
                        activate_main_window(handle, cx);
                    }
                }
            }
        }
    }

    fn request_application_quit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.app_updates.applying() || (self.trash_target.is_some() && self.loading) {
            return false;
        }
        if self.projection_maintenance_busy() {
            self.status = language(cx)
                .pick(
                    "Finish or stop refreshing notebooks before quitting.",
                    "Terminez ou arrêtez l’actualisation des carnets avant de quitter.",
                )
                .into();
            cx.notify();
            return false;
        }
        if self.editing_notebook()
            || self.editing_collection()
            || self
                .global_vocabulary_editor
                .as_ref()
                .is_some_and(|editor| editor.is_dirty())
        {
            self.status = language(cx)
                .pick(
                    "Save or cancel your edits before quitting.",
                    "Enregistrez ou annulez vos modifications avant de quitter.",
                )
                .into();
            cx.notify();
            return false;
        }
        if !self.recording.busy_with_audio() {
            return self.can_close_recording(cx);
        }
        self.quit_after_saving = true;
        if self.recording.has_recording_controls() {
            self.stop_recording(cx);
        }
        false
    }
}

pub(super) fn activate_main_window(handle: AnyWindowHandle, cx: &mut App) {
    restore_main_window(handle, cx, true);
}

pub(super) fn restore_main_window(handle: AnyWindowHandle, cx: &mut App, reveal_hidden: bool) {
    _ = handle.update(cx, |_, window, cx| {
        #[cfg(target_os = "macos")]
        if !restore_macos_window(window, reveal_hidden) {
            return;
        }
        #[cfg(windows)]
        if !restore_windows_window(window, reveal_hidden) {
            return;
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        let _ = reveal_hidden;
        window.activate_window();
        cx.activate(true);
    });
}

#[cfg(windows)]
fn windows_hwnd(window: &Window) -> Option<::windows::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(::windows::Win32::Foundation::HWND(
            handle.hwnd.get() as *mut std::ffi::c_void,
        )),
        _ => None,
    }
}

#[cfg(windows)]
fn hide_windows_window(window: &Window) -> bool {
    use ::windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
    let Some(hwnd) = windows_hwnd(window) else {
        return false;
    };
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    true
}

#[cfg(windows)]
fn restore_windows_window(window: &Window, reveal_hidden: bool) -> bool {
    use ::windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, SW_SHOW, ShowWindow};
    let Some(hwnd) = windows_hwnd(window) else {
        return true;
    };
    if !unsafe { IsWindowVisible(hwnd).as_bool() } {
        if !reveal_hidden {
            return false;
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
    }
    true
}

#[cfg(target_os = "macos")]
fn restore_macos_window(window: &Window, reveal_hidden: bool) -> bool {
    use objc2_app_kit::{NSApplication, NSView};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Some(main_thread) = objc2::MainThreadMarker::new() else {
        return false;
    };
    let app = NSApplication::sharedApplication(main_thread);
    if app.isHidden() {
        if !reveal_hidden {
            return false;
        }
        app.unhide(None);
    }
    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::AppKit(raw) = handle.as_raw()
    {
        // GPUI lends the live AppKit view for this window; use it only on this UI thread.
        let view = unsafe { &*raw.ns_view.as_ptr().cast::<NSView>() };
        if let Some(window) = view.window().filter(|window| window.isMiniaturized()) {
            window.deminiaturize(None);
        }
    }
    true
}
