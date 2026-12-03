use crate::{Reader, appearance::language, button};
use gpui::{AnyElement, ClipboardItem, Context, Role, div, prelude::*};
#[cfg(any(windows, target_os = "macos", target_os = "linux", test))]
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};
use std::{io, path::PathBuf};

impl Reader {
    pub(super) fn render_chrome_setup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        packaged_paths()?;
        let locale = language(cx);
        let title = locale.pick("Chrome meeting companion", "Compagnon de réunion Chrome");
        let published = option_env!("SONAFOLIO_CHROME_STORE_AVAILABLE") == Some("1");
        Some(div().flex().flex_col().gap_2()
            .child(div().id("chrome-companion-heading").role(Role::Heading).aria_level(3).aria_label(title).child(title))
            .when(published, |panel| panel.child(div().text_sm().child(locale.pick(
                "Set up Chrome, then add the Sonafolio companion from the Chrome Web Store.",
                "Configurez Chrome puis ajoutez le compagnon Sonafolio depuis le Chrome Web Store.",
            ))))
            .when(!published, |panel| panel.child(div().text_sm().child(locale.pick(
                "Connect Chrome to this copy of Sonafolio. In chrome://extensions, turn on Developer mode, choose Load unpacked, and paste the extension folder path.",
                "Connectez Chrome à cette copie de Sonafolio. Dans chrome://extensions, activez le mode développeur, choisissez Charger l’extension non empaquetée et collez le chemin du dossier.",
            ))))
            .child(div().flex().flex_wrap().gap_2()
                .child(button("setup-chrome-companion", locale.pick("Set up Chrome", "Configurer Chrome").into(), Reader::setup_chrome_companion, cx))
                .when(published, |actions| actions.child(button(
                    "open-chrome-store", locale.pick("Add to Chrome", "Ajouter à Chrome").into(),
                    |_, cx| cx.open_url(&format!("https://chromewebstore.google.com/detail/{}", localscribe_browser_bridge::EXTENSION_ID)), cx)))
                .when(!published, |actions| actions.child(button("copy-chrome-extension", locale.pick("Copy extension folder path", "Copier le chemin de l’extension").into(), Reader::copy_chrome_extension, cx))))
            .into_any_element())
    }

    fn setup_chrome_companion(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some((host, _)) = packaged_paths() else {
            return;
        };
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { register_host(host) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                let locale = language(cx);
                reader.status = match result {
                    Ok(()) => locale
                        .pick(
                            "Chrome setup is ready. Pair the extension during a recording.",
                            "Chrome est prêt. Associez l’extension pendant un enregistrement.",
                        )
                        .into(),
                    Err(error) => locale.pick(
                        format!("Could not set up Chrome. {error}"),
                        format!("Impossible de configurer Chrome. {error}"),
                    ),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_chrome_extension(&mut self, cx: &mut Context<Self>) {
        if let Some((_, extension)) = packaged_paths() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                extension.to_string_lossy().into_owned(),
            ));
            self.status = language(cx)
                .pick(
                    "Copied the Chrome extension folder path.",
                    "Le chemin du dossier de l’extension Chrome a été copié.",
                )
                .into();
            cx.notify();
        }
    }
}

fn packaged_paths() -> Option<(PathBuf, PathBuf)> {
    let executable = std::env::current_exe().ok()?;
    let directory = executable.parent()?;
    let (host, extension) = match std::env::consts::OS {
        "windows" => (
            directory.join("localscribe-browser-host.exe"),
            directory.join("browser/chrome"),
        ),
        "macos" => (
            directory.join("localscribe-browser-host"),
            directory.parent()?.join("Resources/browser/chrome"),
        ),
        "linux" => (
            directory.join("localscribe-browser-host"),
            directory.join("browser/chrome"),
        ),
        _ => return None,
    };
    (host.is_file() && extension.join("manifest.json").is_file()).then_some((host, extension))
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn register_host(host: PathBuf) -> io::Result<()> {
    #[cfg(windows)]
    let directory = localscribe_notebook::vocabulary::store::user_settings_dir()
        .ok_or_else(|| io::Error::other("Windows Local AppData is unavailable."))?
        .join("browser");
    #[cfg(target_os = "macos")]
    let directory = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("The user home directory is unavailable."))?
        .join("Library/Application Support/Google/Chrome/NativeMessagingHosts");
    #[cfg(target_os = "linux")]
    let directory = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("The user home directory is unavailable."))?
        .join(".config/google-chrome/NativeMessagingHosts");
    let manifest = directory.join("ai.localscribe.meeting.json");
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
    use localscribe_browser_bridge::{EXTENSION_ID, HOST_NAME, write_host_manifest};
    use serde_json::Value;

    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("The Chrome manifest directory is unavailable."))?;
    fs::create_dir_all(parent)?;
    let _guard = localscribe_notebook::lock_session(parent)?;
    match fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.file_type().is_file() && metadata.len() <= 65536 => {
            let existing: Value = serde_json::from_reader(fs::File::open(destination)?.take(65536))
                .map_err(io::Error::other)?;
            let origin = format!("chrome-extension://{EXTENSION_ID}/");
            if existing["name"] != HOST_NAME
                || existing["type"] != "stdio"
                || existing["allowed_origins"] != serde_json::json!([origin])
            {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "The existing Chrome host registration belongs to another application.",
                ));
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
    let key = "Software\\Google\\Chrome\\NativeMessagingHosts\\ai.localscribe.meeting"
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
        install_host_manifest(&host, &manifest).unwrap();
        install_host_manifest(&other_host, &manifest).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        assert_eq!(
            value["path"].as_str(),
            other_host.canonicalize().unwrap().to_str()
        );
        let foreign = br#"{"name":"other.host"}"#;
        fs::write(&manifest, foreign).unwrap();
        assert_eq!(
            install_host_manifest(&host, &manifest).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&manifest).unwrap(), foreign);
    }
}
