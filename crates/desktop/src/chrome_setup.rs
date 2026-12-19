use crate::{Reader, appearance::language, button};
use gpui::{AnyElement, Context, Role, div, prelude::*};
#[cfg(any(windows, target_os = "macos", target_os = "linux", test))]
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};
use std::{io, path::PathBuf};

#[derive(Default)]
pub(super) enum ChromeSetup {
    #[default]
    Idle,
    Registering,
    Instructions,
    Repaired,
    Error(String),
}

impl Reader {
    pub(super) fn render_chrome_setup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        desktop_host()?;
        let locale = language(cx);
        let title = locale.text("chrome-companion");
        let panel = div()
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .child(
                crate::controls::action_row()
                    .child(
                        div()
                            .text_size(gpui::px(16.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(crate::controls::help(
                        "chrome-capture-help",
                        locale.text("optional-capture-only-the-meet-or-teams"),
                        cx,
                    )),
            )
            .child(
                crate::controls::action_row()
                    .child(
                        button(
                            "setup-chrome-companion",
                            locale.text("add-to-chrome").into(),
                            Reader::setup_chrome_companion,
                            cx,
                        )
                        .disabled(matches!(self.chrome_setup, ChromeSetup::Registering)),
                    )
                    .child(
                        button(
                            "repair-chrome-companion",
                            locale.text("repair-chrome-connection").into(),
                            |reader, cx| reader.connect_chrome(false, cx),
                            cx,
                        )
                        .disabled(matches!(self.chrome_setup, ChromeSetup::Registering)),
                    )
                    .when(!self.companion.trusted.is_empty(), |actions| {
                        actions.child(button(
                            "chrome-revoke",
                            locale.text("companion-revoke").into(),
                            Reader::revoke_companion,
                            cx,
                        ))
                    }),
            );
        let panel = match &self.chrome_setup {
            ChromeSetup::Idle => panel,
            ChromeSetup::Registering => panel.child(
                div()
                    .id("chrome-registering")
                    .role(Role::Status)
                    .text_sm()
                    .child(locale.text("connecting-sonafolio-to-chrome")),
            ),
            ChromeSetup::Error(message) => panel.child(
                div()
                    .id("chrome-setup-error")
                    .role(Role::Alert)
                    .text_sm()
                    .child(message.clone()),
            ),
            ChromeSetup::Repaired => panel.child(
                div()
                    .id("chrome-repaired")
                    .role(Role::Status)
                    .text_sm()
                    .child(locale.text("chrome-connection-repaired")),
            ),
            ChromeSetup::Instructions => panel.child(
                div()
                    .id("chrome-next-step")
                    .role(Role::Status)
                    .aria_label(title)
                    .text_sm()
                    .child(locale.text("add-the-extension-in-chrome-then-pair")),
            ),
        };
        Some(panel.into_any_element())
    }

    fn setup_chrome_companion(&mut self, cx: &mut Context<Self>) {
        self.connect_chrome(true, cx);
    }

    fn connect_chrome(&mut self, open_store: bool, cx: &mut Context<Self>) {
        if matches!(self.chrome_setup, ChromeSetup::Registering) {
            return;
        }
        let Some(host) = desktop_host() else {
            return;
        };
        self.chrome_setup = ChromeSetup::Registering;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { register_host(host) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let locale = language(cx);
                reader.chrome_setup = match result {
                    Ok(()) if open_store => {
                        let id = sonafolio_browser_bridge::store_extension_id();
                        cx.open_url(&format!("https://chromewebstore.google.com/detail/{id}"));
                        ChromeSetup::Instructions
                    }
                    Ok(()) => ChromeSetup::Repaired,
                    Err(error) => ChromeSetup::Error(
                        locale
                            .message("could-not-set-up-chrome", &[("error", (error).to_string())]),
                    ),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn repair_chrome_registration(&self, cx: &mut Context<Self>) {
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if let Some(host) = desktop_host() {
            cx.background_spawn(async move {
                let result =
                    chrome_manifest_path().and_then(|manifest| {
                        match fs::symlink_metadata(&manifest) {
                            Ok(_) => install_host_manifest(&host, &manifest),
                            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                            Err(error) => Err(error),
                        }
                    });
                if let Err(error) = result {
                    eprintln!("Could not refresh the Chrome host registration: {error}");
                }
            })
            .detach();
        }
    }
}

fn desktop_host() -> Option<PathBuf> {
    sonafolio_browser_bridge::host::desktop_executable()
        .ok()
        .filter(|path| path.is_file())
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn chrome_manifest_path() -> io::Result<PathBuf> {
    #[cfg(windows)]
    let directory = sonafolio_notebook::vocabulary::store::user_settings_dir()
        .ok_or_else(|| io::Error::other("Windows Local AppData is unavailable."))?
        .join("browser");
    #[cfg(target_os = "macos")]
    let directory = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("The user home directory is unavailable."))?
        .join("Library/Application Support/Google/Chrome/NativeMessagingHosts");
    #[cfg(target_os = "linux")]
    let directory = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or_else(|| io::Error::other("The user configuration directory is unavailable."))?
        .join("google-chrome/NativeMessagingHosts");
    Ok(directory.join("ai.sonafolio.meeting.json"))
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn register_host(host: PathBuf) -> io::Result<()> {
    let manifest = chrome_manifest_path()?;
    install_host_manifest(&host, &manifest)?;
    #[cfg(windows)]
    register_windows(&manifest)?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn register_host(_host: PathBuf) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Chrome setup is unavailable on this platform.",
    ))
}

#[cfg(any(windows, target_os = "macos", target_os = "linux", test))]
fn install_host_manifest(host: &Path, destination: &Path) -> io::Result<()> {
    use serde_json::Value;
    use sonafolio_browser_bridge::{
        EXTENSION_ID, HOST_NAME, companion_origins, write_host_manifest,
    };

    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("The Chrome manifest directory is unavailable."))?;
    fs::create_dir_all(parent)?;
    let _guard = sonafolio_notebook::lock_session(parent)?;
    match fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.file_type().is_file() && metadata.len() <= 65536 => {
            let existing: Value = serde_json::from_reader(fs::File::open(destination)?.take(65536))
                .map_err(io::Error::other)?;
            let origin = format!("chrome-extension://{EXTENSION_ID}/");
            let origins = &existing["allowed_origins"];
            if existing["name"] != HOST_NAME
                || existing["type"] != "stdio"
                || (*origins != serde_json::json!([origin])
                    && *origins != serde_json::json!([origin, companion_origins()[0]])
                    && *origins != serde_json::json!(companion_origins()))
            {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "The existing Chrome host registration belongs to another application.",
                ));
            }
            if *origins == serde_json::json!(companion_origins())
                && existing["path"].as_str() == host.canonicalize()?.to_str()
            {
                return Ok(());
            }
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "The existing Chrome host registration is not a regular manifest file.",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let staging = tempfile::tempdir_in(parent)?;
    let generated = staging.path().join("manifest.json");
    write_host_manifest(host, &generated)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(&fs::read(generated)?)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(destination)
        .map_err(|error| error.error)?;
    Ok(())
}

#[cfg(windows)]
fn register_windows(manifest: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW},
    };
    let key = "Software\\Google\\Chrome\\NativeMessagingHosts\\ai.sonafolio.meeting"
        .encode_utf16()
        .chain([0])
        .collect::<Vec<_>>();
    let value = manifest
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    let result = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            std::ptr::null(),
            REG_SZ,
            value.as_ptr().cast(),
            std::mem::size_of_val(value.as_slice()) as u32,
        )
    };
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_can_rebind_the_packaged_host_and_preserves_a_foreign_manifest() {
        let root = tempfile::tempdir().unwrap();
        let host = root.path().join("host");
        let other_host = root.path().join("moved-host");
        let manifest = root.path().join("browser/manifest.json");
        fs::write(&host, b"fixture").unwrap();
        fs::write(&other_host, b"fixture").unwrap();
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(&manifest, serde_json::to_vec(&serde_json::json!({
            "name": sonafolio_browser_bridge::HOST_NAME,
            "type": "stdio",
            "allowed_origins": [format!("chrome-extension://{}/", sonafolio_browser_bridge::EXTENSION_ID)]
        })).unwrap()).unwrap();
        install_host_manifest(&host, &manifest).unwrap();
        let mut legacy: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        legacy["allowed_origins"].as_array_mut().unwrap().insert(
            0,
            format!(
                "chrome-extension://{}/",
                sonafolio_browser_bridge::EXTENSION_ID
            )
            .into(),
        );
        fs::write(&manifest, serde_json::to_vec(&legacy).unwrap()).unwrap();
        install_host_manifest(&other_host, &manifest).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        assert_eq!(
            value["path"].as_str(),
            other_host.canonicalize().unwrap().to_str()
        );
        assert_eq!(
            value["allowed_origins"],
            serde_json::json!(sonafolio_browser_bridge::companion_origins())
        );
        let mut unexpected_origin = value;
        unexpected_origin["allowed_origins"]
            .as_array_mut()
            .unwrap()
            .push("chrome-extension://unrelated/".into());
        let unexpected_origin = serde_json::to_vec(&unexpected_origin).unwrap();
        fs::write(&manifest, &unexpected_origin).unwrap();
        assert_eq!(
            install_host_manifest(&host, &manifest).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&manifest).unwrap(), unexpected_origin);
        let foreign = br#"{"name":"other.host"}"#;
        fs::write(&manifest, foreign).unwrap();
        assert_eq!(
            install_host_manifest(&host, &manifest).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&manifest).unwrap(), foreign);
    }
}
