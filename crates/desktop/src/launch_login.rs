use crate::{Reader, appearance::language, button};
use gpui::{Context, Role, div, prelude::*};
use std::io;

#[derive(Clone, Copy, Default)]
pub(super) enum LoginItem {
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    Disabled,
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    Enabled,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    PendingApproval,
    #[default]
    Unavailable,
}

#[cfg(windows)]
pub(super) fn refresh_windows_registration() {
    let _ = native::status();
}

impl Reader {
    pub(super) fn refresh_login_item(&mut self) {
        self.login_item = native::status().unwrap_or_default();
    }

    pub(super) fn render_login_item(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let locale = language(cx);
        let (button_label, enable) = match self.login_item {
            LoginItem::Disabled => (
                locale.pick(
                    "Launch at sign-in · Off",
                    "Lancement à l’ouverture de session · Désactivé",
                ),
                true,
            ),
            LoginItem::Enabled => (
                locale.pick(
                    "Launch at sign-in · On",
                    "Lancement à l’ouverture de session · Activé",
                ),
                false,
            ),
            LoginItem::PendingApproval => (
                locale.pick("Remove login item", "Retirer l’élément d’ouverture"),
                false,
            ),
            LoginItem::Unavailable => return None,
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().flex().child(button(
                    "launch-at-login",
                    button_label.into(),
                    move |reader, cx| reader.set_login_item(enable, cx),
                    cx,
                )))
                .when(
                    matches!(self.login_item, LoginItem::PendingApproval),
                    |section| {
                        let message = locale.pick(
                            "Approve Sonafolio in System Settings under General → Login Items.",
                            "Autorisez Sonafolio dans Réglages Système → Général → Ouverture.",
                        );
                        section.child(
                            div()
                                .id("login-item-approval")
                                .role(Role::Status)
                                .aria_label(message)
                                .text_sm()
                                .child(message),
                        )
                    },
                ),
        )
    }

    fn set_login_item(&mut self, enable: bool, cx: &mut Context<Self>) {
        if !self.settings_open {
            return;
        }
        let result = native::set_enabled(enable);
        self.refresh_login_item();
        let locale = language(cx);
        self.status = match result {
            Ok(()) => String::new(),
            Err(error) => locale.pick(
                format!("Could not change launch at sign-in. {error}"),
                format!("Impossible de modifier le lancement à l’ouverture de session. {error}"),
            ),
        };
        cx.notify();
    }
}

#[cfg(windows)]
mod native {
    use super::{LoginItem, io};
    use std::{os::windows::ffi::OsStrExt, path::Path, ptr};
    use windows::core::w;
    use windows_sys::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS},
            System::Registry::{
                HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
                RegSetKeyValueW,
            },
        },
        core::PCWSTR,
    };

    const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run").as_ptr();
    const NAME: PCWSTR = w!("SonafolioPreview").as_ptr();
    const MAX_RUN_UNITS: usize = 260;

    pub(super) fn status() -> io::Result<LoginItem> {
        let mut data = [0u16; MAX_RUN_UNITS + 1];
        let mut size = size_of_val(&data) as u32;
        // The size covers the full UTF-16 buffer, including the terminating NUL.
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                RUN,
                NAME,
                RRF_RT_REG_SZ,
                ptr::null_mut(),
                data.as_mut_ptr().cast(),
                &mut size,
            )
        };
        match result {
            ERROR_SUCCESS => {
                let executable = std::env::current_exe()?;
                if data.starts_with(&command(&executable)?) {
                    return Ok(LoginItem::Enabled);
                }
                // Only migrate a Run entry owned by this installation.
                if data.starts_with(&command(
                    &executable.with_file_name("sonafolio-desktop.exe"),
                )?) {
                    set_enabled(true)?;
                    return Ok(LoginItem::Enabled);
                }
                Ok(LoginItem::Disabled)
            }
            ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA => Ok(LoginItem::Disabled),
            error => Err(io::Error::from_raw_os_error(error as i32)),
        }
    }

    pub(super) fn set_enabled(enabled: bool) -> io::Result<()> {
        let result = if enabled {
            let command = command(&std::env::current_exe()?)?;
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    RUN,
                    NAME,
                    REG_SZ,
                    command.as_ptr().cast(),
                    size_of_val(command.as_slice()) as u32,
                )
            }
        } else {
            let result = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) };
            if result == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            result
        };
        if result == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(result as i32))
        }
    }

    fn command(path: &Path) -> io::Result<Vec<u16>> {
        let quote = u16::from(b'"');
        let command = [quote]
            .into_iter()
            .chain(path.as_os_str().encode_wide())
            .chain([quote, 0])
            .collect::<Vec<_>>();
        if command.len() > MAX_RUN_UNITS + 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Use an installation path short enough for the Windows Run registry entry.",
            ));
        }
        Ok(command)
    }
}

#[cfg(target_os = "macos")]
mod native {
    use super::{LoginItem, io};
    use objc2::{
        msg_send,
        rc::Retained,
        runtime::{AnyClass, AnyObject, Bool},
    };

    #[link(name = "ServiceManagement", kind = "framework")]
    unsafe extern "C" {
        #[link_name = "OBJC_CLASS_$_SMAppService"]
        static SM_APP_SERVICE: AnyClass;
    }

    fn main_app() -> io::Result<Retained<AnyObject>> {
        let app: Option<Retained<AnyObject>> =
            unsafe { msg_send![&SM_APP_SERVICE, mainAppService] };
        app.ok_or_else(|| io::Error::other("Could not locate the Sonafolio login item."))
    }

    pub(super) fn status() -> io::Result<LoginItem> {
        let app = main_app()?;
        let status: i64 = unsafe { msg_send![&*app, status] };
        Ok(match status {
            0 => LoginItem::Disabled,
            1 => LoginItem::Enabled,
            2 => LoginItem::PendingApproval,
            _ => LoginItem::Unavailable,
        })
    }

    pub(super) fn set_enabled(enabled: bool) -> io::Result<()> {
        let app = main_app()?;
        let error = std::ptr::null_mut::<*mut AnyObject>();
        let registered: Bool = unsafe {
            if enabled {
                msg_send![&*app, registerAndReturnError: error]
            } else {
                msg_send![&*app, unregisterAndReturnError: error]
            }
        };
        if registered.as_bool() || matches!(status()?, LoginItem::PendingApproval) && enabled {
            Ok(())
        } else {
            Err(io::Error::other(
                "The system could not change this app’s login registration.",
            ))
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod native {
    use super::{LoginItem, io};

    pub(super) fn status() -> io::Result<LoginItem> {
        Ok(LoginItem::Unavailable)
    }

    pub(super) fn set_enabled(_: bool) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Login items are unavailable.",
        ))
    }
}
