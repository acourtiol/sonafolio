use crate::{
    Reader,
    appearance::language,
    recording,
    status_tray::{StatusTray, TrayAction},
};
use gpui::{AnyWindowHandle, App, AppContext, Context, Window};
use sonafolio_recorder::Phase;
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
        self.system_tray = StatusTray::new().inspect_err(|e| eprintln!("{e}")).ok();
        let handle = window.window_handle();
        cx.spawn(async move |entity, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let result = cx.update_window(handle, |_, window, app| {
                    let _ = entity.update(app, |reader, cx| {
                        reader.poll_system_tray(window, handle, cx);
                    });
                });
                if result.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn poll_system_tray(
        &mut self,
        window: &mut Window,
        handle: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        #[cfg(not(windows))]
        let _ = window;
        let phase = self
            .recording
            .active
            .as_ref()
            .map(|recording| recording.progress().phase);
        let phase = phase.or(self
            .recording
            .busy_with_audio()
            .then_some(Phase::Finalizing));
        let muted = self.recording.microphone_for_meeting_reminder();
        let actions = if let Some(tray) = &mut self.system_tray {
            tray.set_state(
                phase,
                muted,
                language(cx),
                self.recording
                    .active
                    .as_ref()
                    .map(|r| r.progress().elapsed.as_secs()),
            );
            tray.drain_actions()
        } else {
            // The Windows menu shares the event queue but works without a tray icon.
            crate::status_tray::drain_menu_actions(phase, muted)
        };
        if self.quit_after_saving {
            if self.request_application_quit(cx) {
                cx.quit();
            }
            return;
        }
        for action in actions {
            match action {
                TrayAction::Open => {
                    activate_main_window(handle, cx);
                }
                TrayAction::Companion => self.open_companion(cx),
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
                TrayAction::Microphone => {
                    if self.recording.microphone_for_meeting_reminder().is_some() {
                        self.toggle_recording_microphone(cx);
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
                TrayAction::Native(index) => {
                    #[cfg(windows)]
                    if let Some(action) = self
                        .native_menu
                        .as_ref()
                        .and_then(|menu| menu.action(index))
                    {
                        window.dispatch_action(action, cx);
                    }
                    #[cfg(not(windows))]
                    let _ = index;
                }
            }
        }
    }

    pub(super) fn request_application_quit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.trash_target.is_some() && self.loading {
            return false;
        }
        if self.projection_maintenance_busy() {
            self.status = language(cx)
                .text("finish-or-stop-refreshing-notebooks-before-quitting")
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
                .text("save-or-cancel-your-edits-before-quitting")
                .into();
            cx.notify();
            return false;
        }
        if !self.recording.busy_with_audio() && !self.recording.saving_recordings() {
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
pub(super) fn restore_macos_window(window: &Window, reveal_hidden: bool) -> bool {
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
        app.unhideWithoutActivation();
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
