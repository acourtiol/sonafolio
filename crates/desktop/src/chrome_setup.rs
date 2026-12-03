use crate::{Reader, appearance::language, button};
use gpui::{AnyElement, ClipboardItem, Context, Role, div, prelude::*};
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
    Error(String),
}

impl Reader {
    pub(super) fn render_chrome_setup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        packaged_paths()?;
        let locale = language(cx);
        let title = locale.pick("Chrome companion", "Compagnon Chrome");
        let published = localscribe_browser_bridge::store_extension_id().is_some();
        let panel = div()
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .child(button(
                "setup-chrome-companion",
                locale.pick("Add to Chrome…", "Ajouter à Chrome…").into(),
                Reader::setup_chrome_companion,
                cx,
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(crate::appearance::colors(cx).muted)
                    .child(locale.pick(
                        "Optional · Capture only the Meet or Teams tab you select.",
                        "Facultatif · Capturez uniquement l’onglet Meet ou Teams choisi.",
                    )),
            );
        let panel = match &self.chrome_setup {
            ChromeSetup::Idle => panel,
            ChromeSetup::Registering => panel.child(
                div()
                    .id("chrome-registering")
                    .role(Role::Status)
                    .text_sm()
                    .child(locale.pick(
                        "Connecting Sonafolio to Chrome…",
                        "Connexion de Sonafolio à Chrome…",
                    )),
            ),
            ChromeSetup::Error(message) => panel.child(
                div()
                    .id("chrome-setup-error")
                    .role(Role::Alert)
                    .text_sm()
                    .child(message.clone()),
            ),
            ChromeSetup::Instructions => {
                let help = if published {
                    locale.pick("Add the extension in Chrome, then pair your meeting tab during recording.",
                "Ajoutez l’extension dans Chrome puis associez votre onglet pendant l’enregistrement.")
                } else if cfg!(target_os = "macos") {
                    locale.pick("Folder copied. In chrome://extensions, turn on Developer mode and choose Load unpacked. In the folder picker press ⌘⇧G, paste the path, press Return, then choose Open. Open your meeting and click Sonafolio to check the connection.",
                        "Dossier copié. Dans chrome://extensions, activez le mode développeur et choisissez Charger l’extension non empaquetée. Dans le sélecteur, appuyez sur ⌘⇧G, collez le chemin, appuyez sur Entrée puis choisissez Ouvrir. Ouvrez votre réunion et cliquez sur Sonafolio pour vérifier la connexion.")
                } else if cfg!(windows) {
                    locale.pick("Folder copied. In chrome://extensions, turn on Developer mode and choose Load unpacked. In the folder picker press Alt+D, paste the path, press Enter, then choose Select Folder. Open your meeting and click Sonafolio to check the connection.",
                        "Dossier copié. Dans chrome://extensions, activez le mode développeur et choisissez Charger l’extension non empaquetée. Dans le sélecteur, appuyez sur Alt+D, collez le chemin, appuyez sur Entrée puis choisissez Sélectionner un dossier. Ouvrez votre réunion et cliquez sur Sonafolio pour vérifier la connexion.")
                } else {
                    locale.pick("Folder copied. In chrome://extensions, turn on Developer mode and choose Load unpacked. In the folder picker press Ctrl+L, paste the path, press Enter, then choose Open. Open your meeting and click Sonafolio to check the connection.",
                        "Dossier copié. Dans chrome://extensions, activez le mode développeur et choisissez Charger l’extension non empaquetée. Dans le sélecteur, appuyez sur Ctrl+L, collez le chemin, appuyez sur Entrée puis choisissez Ouvrir. Ouvrez votre réunion et cliquez sur Sonafolio pour vérifier la connexion.")
                };
                panel
                    .child(
                        div()
                            .id("chrome-next-step")
                            .role(Role::Status)
                            .aria_label(title)
                            .text_sm()
                            .child(help),
                    )
                    .when(!published, |s| {
                        s.child(button(
                            "copy-chrome-extension",
                            locale
                                .pick("Copy folder path again", "Recopier le chemin du dossier")
                                .into(),
                            Reader::copy_chrome_extension,
                            cx,
                        ))
                    })
            }
        };
        Some(panel.into_any_element())
    }

    fn setup_chrome_companion(&mut self, cx: &mut Context<Self>) {
        if matches!(self.chrome_setup, ChromeSetup::Registering) {
            return;
        }
        let Some((host, extension)) = packaged_paths() else {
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
                    Ok(()) => {
                        if let Some(id) = localscribe_browser_bridge::store_extension_id() {
                            cx.open_url(&format!("https://chromewebstore.google.com/detail/{id}"));
                        } else {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                extension.to_string_lossy().into_owned(),
                            ));
                            open_chrome_extensions_page();
                        }
                        ChromeSetup::Instructions
                    }
                    Err(error) => ChromeSetup::Error(locale.pick(
                        format!("Could not set up Chrome. {error}"),
                        format!("Impossible de configurer Chrome. {error}"),
                    )),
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

// Internal Chrome pages need Chrome itself, even when another browser is the default.
// The panel also gives the address if Chrome is installed in a nonstandard location.
fn open_chrome_extensions_page() {
    #[cfg(target_os = "linux")]
    let candidates: Vec<PathBuf> = vec!["google-chrome".into(), "google-chrome-stable".into()];
    #[cfg(windows)]
    let candidates: Vec<PathBuf> = ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|dir| PathBuf::from(dir).join("Google/Chrome/Application/chrome.exe"))
        .collect();
    #[cfg(target_os = "macos")]
    let candidates: Vec<PathBuf> = vec!["/usr/bin/open".into()];
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let candidates: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        let mut command = std::process::Command::new(candidate);
        #[cfg(target_os = "macos")]
        command.args(["-b", "com.google.Chrome"]);
        if let Ok(mut child) = command.arg("chrome://extensions/").spawn() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            break;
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
    let directory = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or_else(|| io::Error::other("The user configuration directory is unavailable."))?
        .join("google-chrome/NativeMessagingHosts");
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
    use localscribe_browser_bridge::{
        EXTENSION_ID, HOST_NAME, companion_origins, write_host_manifest,
    };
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
            let origins = &existing["allowed_origins"];
            if existing["name"] != HOST_NAME
                || existing["type"] != "stdio"
                || (*origins != serde_json::json!([origin])
                    && *origins != serde_json::json!(companion_origins()))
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
