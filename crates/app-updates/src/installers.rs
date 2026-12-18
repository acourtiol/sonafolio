//! Signed full installers for installations that do not use Velopack.
use super::*;

const FEED: &str = "releases.installers.json";

#[derive(Clone, Debug)]
pub(super) enum Target {
    #[cfg_attr(not(any(windows, test)), expect(dead_code))]
    Windows(PathBuf),
    #[cfg_attr(not(any(target_os = "linux", test)), expect(dead_code))]
    AppImage(PathBuf),
}

impl Target {
    pub(super) fn detect() -> Option<Self> {
        #[cfg(windows)]
        {
            let exe = std::env::current_exe().ok()?;
            if exe.parent()?.join("AppxManifest.xml").is_file() {
                let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
                if base.is_absolute() {
                    return Some(Self::Windows(base.join("Sonafolio").join("updates")));
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            let image = PathBuf::from(std::env::var_os("APPIMAGE")?);
            let dir = PathBuf::from(std::env::var_os("APPDIR")?);
            if image.is_absolute()
                && image.is_file()
                && !image.is_symlink()
                && dir.join("usr/bin/sonafolio-desktop").canonicalize().ok()?
                    == std::env::current_exe().ok()?
            {
                return Some(Self::AppImage(image));
            }
        }
        None
    }
    fn filename(&self, version: &str) -> String {
        match self {
            Self::Windows(_) => format!("Sonafolio-{version}-windows.msixbundle"),
            Self::AppImage(_) => format!(
                "Sonafolio-{version}-linux-{}.AppImage",
                if cfg!(target_arch = "aarch64") {
                    "arm64"
                } else {
                    "x64"
                }
            ),
        }
    }
    fn destination(&self, asset: &VelopackAsset) -> PathBuf {
        match self {
            Self::Windows(dir) => dir.join(&asset.FileName),
            Self::AppImage(path) => path.with_file_name(format!(".{}.download", asset.FileName)),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Installer {
    target: Target,
    original: Option<VelopackAsset>,
}

#[derive(Deserialize)]
struct Pin {
    bytes: u64,
    sha256: String,
}

fn pinned_asset(data: &[u8], target: &Target, version: &str) -> io::Result<VelopackAsset> {
    let name = target.filename(version);
    let mut pins: std::collections::BTreeMap<String, Pin> =
        serde_json::from_slice(data).map_err(io::Error::other)?;
    let pin = pins
        .remove(&name)
        .ok_or_else(|| invalid("Missing installer for this platform and version."))?;
    if pin.bytes == 0
        || pin.bytes > MAX_PACKAGE_BYTES
        || pin.sha256.len() != 64
        || !pin.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid("Invalid installer digest or size."));
    }
    Ok(VelopackAsset {
        PackageId: PACKAGE_ID.into(),
        Version: version.into(),
        Type: "Full".into(),
        FileName: name,
        SHA1: String::new(),
        SHA256: pin.sha256,
        Size: pin.bytes,
        NotesHtml: String::new(),
        NotesMarkdown: String::new(),
    })
}

fn pin(target: &Target, version: &str, cancel: &AtomicBool) -> io::Result<VelopackAsset> {
    let source = format!("{OFFICIAL_RELEASE_ROOT}/download/v{version}");
    let data = read_feed(&source, FEED, cancel)?;
    let sig = read_feed(&source, &format!("{FEED}.sig"), cancel)?;
    verify_signed_feed(
        UPDATE_KEY.ok_or_else(|| invalid("Missing installer key."))?,
        FEED,
        &data,
        &sig,
    )?;
    pinned_asset(&data, target, version)
}

pub(super) fn check(
    target: Target,
    version: &Version,
    current: &str,
    cancel: &AtomicBool,
) -> io::Result<Check> {
    let asset = pin(&target, &version.to_string(), cancel)?;
    // Never replace an unrelated file selected through an environment variable.
    let original = if let Target::AppImage(path) = &target {
        let old = pin(&target, current, cancel)?;
        verify_bytes(path, &old, cancel)?;
        Some(old)
    } else {
        None
    };
    let path = target.destination(&asset);
    if matches!(&target, Target::AppImage(current) if *current == path) {
        return Err(invalid("The update path matches the running AppImage."));
    }
    reject_symlink_if_exists(&path)?;
    let staged = path.is_file() && verify_bytes(&path, &asset, cancel).is_ok();
    check_cancelled(cancel)?;
    Ok(Check {
        staged,
        offer: Some(Offer {
            source: format!("{OFFICIAL_RELEASE_ROOT}/download/v{version}"),
            checked_current_version: current.into(),
            channel: String::new(),
            asset,
            installer: Some(Installer { target, original }),
        }),
    })
}

impl Installer {
    pub(super) fn download(
        &self,
        offer: &Offer,
        cancel: &AtomicBool,
        received: &AtomicU64,
    ) -> io::Result<()> {
        let dest = self.target.destination(&offer.asset);
        let parent = dest
            .parent()
            .ok_or_else(|| invalid("Missing installer directory."))?;
        fs::create_dir_all(parent)?;
        reject_symlink_if_exists(&dest)?;
        let mut file = NamedTempFile::new_in(parent)?;
        let mut written = 0u64;
        download_remote(&offer.source, &offer.asset.FileName, cancel, &mut |chunk| {
            written += chunk.len() as u64;
            if written > offer.bytes() {
                return Err(invalid("Oversized installer."));
            }
            file.write_all(chunk)?;
            received.store(written, Ordering::Relaxed);
            Ok(())
        })?;
        file.as_file().sync_all()?;
        verify_bytes(file.path(), &offer.asset, cancel)?;
        check_cancelled(cancel)?;
        file.persist(dest).map_err(|e| e.error)?;
        Ok(())
    }

    pub(super) fn apply(&self, asset: &VelopackAsset, cancel: &AtomicBool) -> io::Result<()> {
        let staged = self.target.destination(asset);
        reject_symlink_if_exists(&staged)?;
        verify_bytes(&staged, asset, cancel)?;
        match (&self.target, &self.original) {
            #[cfg(windows)]
            (Target::Windows(_), None) => open::that_detached(staged),
            #[cfg(any(target_os = "linux", all(test, unix)))]
            (Target::AppImage(path), Some(original)) => {
                use std::os::unix::fs::PermissionsExt;
                reject_symlink_if_exists(path)?;
                verify_bytes(path, original, cancel)?;
                fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
                fs::rename(staged, path)
            }
            _ => Err(invalid("Installer does not match this computer.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn replace_only_an_unmodified_appimage_with_the_verified_download() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("Sonafolio.AppImage");
        let target = Target::AppImage(image.clone());
        let build = |version, bytes: &[u8]| {
            let pins = serde_json::to_vec(&serde_json::json!({
                (target.filename(version)):{"bytes":bytes.len(),"sha256":hex_lower(&Sha256::digest(bytes))}
            })).unwrap();
            pinned_asset(&pins, &target, version).unwrap()
        };
        let next = build("1.3.0", b"new");
        let original = build("1.2.0", b"old");
        let stage = target.destination(&next);
        let installer = Installer {
            target,
            original: Some(original),
        };
        let cancel = AtomicBool::new(false);
        fs::write(&image, b"old").unwrap();
        fs::write(&stage, b"bad").unwrap();
        assert!(installer.apply(&next, &cancel).is_err());
        assert_eq!(fs::read(&image).unwrap(), b"old");
        fs::write(&image, b"alt").unwrap();
        fs::write(&stage, b"new").unwrap();
        assert!(installer.apply(&next, &cancel).is_err());
        fs::write(&image, b"old").unwrap();
        installer.apply(&next, &cancel).unwrap();
        assert_eq!(fs::read(&image).unwrap(), b"new");
        assert!(!stage.exists());
    }

    #[test]
    fn exact_installer_version_architecture_and_digest_are_required() {
        let app = Target::AppImage("Sonafolio.AppImage".into());
        let win = Target::Windows("updates".into());
        let pins = serde_json::to_vec(&serde_json::json!({
            "Sonafolio-1.3.0-windows.msixbundle":{"bytes":32,"sha256":"ab".repeat(32)}
        }))
        .unwrap();
        assert!(pinned_asset(&pins, &win, "1.3.0").is_ok());
        assert!(pinned_asset(&pins, &win, "1.3.1").is_err());
        assert!(pinned_asset(&pins, &app, "1.3.0").is_err());
        assert!(pinned_asset(&pins, &win, "../").is_err());
    }
}
