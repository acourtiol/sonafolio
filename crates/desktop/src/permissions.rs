use crate::Reader;
use gpui::{AnyElement, Context};
#[cfg(target_os = "macos")]
use {
    crate::{appearance::language, button},
    gpui::{div, prelude::*},
};

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
}

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
}

#[cfg(target_os = "macos")]
#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVMediaTypeAudio: &'static objc2_foundation::NSString;
}

#[cfg(target_os = "macos")]
fn microphone_status() -> &'static str {
    // SAFETY: AVCaptureDevice returns AVAuthorizationStatus (NSInteger).
    let status: isize = unsafe {
        objc2::msg_send![objc2::class!(AVCaptureDevice),authorizationStatusForMediaType:AVMediaTypeAudio]
    };
    match status {
        3 => "mac-mic-ready",
        0 => "mac-mic-pending",
        _ => "mac-mic-denied",
    }
}

pub(super) fn scoped() -> bool {
    sonafolio_recorder::meeting_mute_access()
        == sonafolio_recorder::MeetingMuteAccess::PerApplication
}

/// Never request access while rendering settings. ScreenCaptureKit requests it
/// only after the user explicitly opens the presentation picker.
pub(super) fn panel(cx: &mut Context<Reader>, screen_only: bool) -> Option<AnyElement> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (cx, screen_only);
        None
    }
    #[cfg(target_os = "macos")]
    {
        let locale = language(cx);
        // SAFETY: both preflight functions take no arguments and return scalar values.
        let screen = unsafe { CGPreflightScreenCaptureAccess() };
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(locale.text("mac-access-title")),
                    )
                    .when(!screen_only, |row| {
                        row.child(crate::controls::help(
                            "mac-screen-info",
                            locale.text(if screen {
                                "mac-screen-ready"
                            } else {
                                "mac-screen-help"
                            }),
                            cx,
                        ))
                    }),
            )
            .when(screen_only, |panel| {
                panel.child(locale.text(if screen {
                    "mac-screen-ready"
                } else {
                    "mac-screen-help"
                }))
            });
        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        for (key, pane) in [
            ("mac-screen", "Privacy_ScreenCapture"),
            ("mac-microphone", "Privacy_Microphone"),
            if scoped() {
                ("mac-privacy", "")
            } else {
                ("mac-accessibility", "Privacy_Accessibility")
            },
        ] {
            if screen_only && key != "mac-screen" {
                continue;
            }
            actions = actions.child(button(
                key,
                locale.text(key).into(),
                move |_, cx| {
                    if pane.is_empty() {
                        cx.open_url("x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension");
                        return;
                    }
                    cx.open_url(&format!(
                        "x-apple.systempreferences:com.apple.preference.security?{pane}"
                    ));
                },
                cx,
            ));
        }
        if !screen_only {
            panel = panel.child(div().text_sm().child(locale.text(microphone_status())));
            actions = actions.child(crate::controls::help(
                "mac-privacy-info",
                locale.text(if scoped() {
                    "mac-scoped-help"
                } else if unsafe { AXIsProcessTrusted() } != 0 {
                    "mac-ax-ready"
                } else {
                    "mac-ax-help"
                }),
                cx,
            ));
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(bundle) = exe
                .ancestors()
                .find(|p| p.extension().is_some_and(|ext| ext == "app"))
        {
            let path = bundle.to_owned();
            actions = actions.child(button(
                "mac-reveal",
                locale.text("mac-reveal").into(),
                move |_, cx| cx.reveal_path(&path),
                cx,
            ));
        }
        Some(
            panel
                .child(actions.child(button(
                    "mac-recheck",
                    locale.text("mac-recheck").into(),
                    |_, cx| cx.notify(),
                    cx,
                )))
                .into_any_element(),
        )
    }
}
