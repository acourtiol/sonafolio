//! Explicit, pinned application updates using Velopack for install discovery and apply.
//!
//! Automatic downloads run while idle by default. Applying is a separate explicit operation and
//! never exits the caller; the desktop decides when it is safe to close after the updater waits.

use reqwest::{Client as HttpClient, Response, StatusCode};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{runtime::Builder, time::Instant};
use url::Url;
use velopack::{
    UpdateManager, VelopackAsset,
    locator::{LocationContext, VelopackLocator, auto_locate_app_manifest},
    sources::NoneSource,
};

pub mod components;
mod installers;
pub mod runtimes;

/// A validated stable GitHub release of the official desktop application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfficialRelease {
    pub version: Version,
    pub url: String,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
    #[serde(default)]
    browser_download_url: String,
}

const OFFICIAL_RELEASE_ROOT: &str = "https://github.com/acourtiol/sonafolio/releases";
const MAX_RELEASE_PAGES: u8 = 10;

fn newest_compatible_release(body: &str) -> io::Result<Option<OfficialRelease>> {
    let releases: Vec<GithubRelease> = serde_json::from_str(body).map_err(io::Error::other)?;
    Ok(releases
        .into_iter()
        .filter_map(|release| {
            if release.draft
                || release.prerelease
                || release.html_url != format!("{OFFICIAL_RELEASE_ROOT}/tag/{}", release.tag_name)
            {
                return None;
            }
            let version = Version::parse(release.tag_name.strip_prefix('v')?).ok()?;
            if !version.pre.is_empty() || !version.build.is_empty() {
                return None;
            }
            let mut names = vec![
                format!("Sonafolio-{version}-macos-arm64.dmg"),
                "SHA256SUMS".to_owned(),
                "SHA256SUMS.sigstore.json".to_owned(),
            ];
            if version >= Version::new(1, 2, 0) {
                names.extend([
                    format!("Sonafolio-{version}-windows-x64.exe"),
                    format!("Sonafolio-{version}-windows-arm64.exe"),
                    format!("Sonafolio-{version}-linux-x64.AppImage"),
                    format!("Sonafolio-{version}-linux-arm64.AppImage"),
                ]);
            } else {
                names.extend([
                    format!("Sonafolio-{version}-windows-x64.exe"),
                    format!("sonafolio_{version}_amd64.deb"),
                    format!("sonafolio-{version}-1.x86_64.rpm"),
                ]);
                if version >= Version::new(1, 1, 2) {
                    names.extend([
                        format!("Sonafolio-{version}-windows-arm64.exe"),
                        format!("sonafolio_{version}_arm64.deb"),
                        format!("sonafolio-{version}-1.aarch64.rpm"),
                    ]);
                }
            }
            let mut seen = std::collections::BTreeSet::new();
            if release
                .assets
                .iter()
                .any(|asset| !seen.insert(asset.name.as_str()))
            {
                return None;
            }
            names
                .iter()
                .all(|name| {
                    release.assets.iter().any(|asset| {
                        &asset.name == name
                            && asset.state == "uploaded"
                            && asset.size > 0
                            && asset.browser_download_url
                                == format!(
                                    "{OFFICIAL_RELEASE_ROOT}/download/{}/{name}",
                                    release.tag_name
                                )
                            && asset
                                .digest
                                .as_deref()
                                .and_then(|digest| digest.strip_prefix("sha256:"))
                                .is_some_and(|digest| {
                                    digest.len() == 64
                                        && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                                })
                    })
                })
                .then_some(OfficialRelease {
                    version,
                    url: release.html_url,
                })
        })
        .max_by(|a, b| a.version.cmp(&b.version)))
}

#[cfg(test)]
mod official_release_tests {
    use super::*;

    #[test]
    fn selects_only_the_newest_complete_release() {
        let fixtures = include_str!("../../../packaging/release/desktop-release-fixtures.json");
        let release = newest_compatible_release(fixtures).unwrap().unwrap();
        assert_eq!(release.version, Version::new(1, 9, 0));
        assert!(is_official_release_newer(&release, "1.8.9"));
        assert!(!is_official_release_newer(&release, "1.9.0"));
        let mut fixtures: Vec<Value> = serde_json::from_str(fixtures).unwrap();
        fixtures[1]["assets"][0]["digest"] = serde_json::json!("unverified");
        assert_eq!(
            newest_compatible_release(&serde_json::to_string(&fixtures).unwrap())
                .unwrap()
                .unwrap()
                .version,
            Version::new(1, 8, 9)
        );
    }
}

/// Compare an official stable release with the installed application version.
pub fn is_official_release_newer(release: &OfficialRelease, installed: &str) -> bool {
    let installed = installed.strip_prefix('v').unwrap_or(installed);
    Version::parse(installed).is_ok_and(|version| release.version > version)
}

/// Find the newest compatible stable release from the official repository.
///
/// The page also serves as a fallback for installations without a signed update channel.
pub fn latest_official_release() -> io::Result<Option<OfficialRelease>> {
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("Sonafolio/", env!("CARGO_PKG_VERSION")))
        .timeout(FEED_TIMEOUT)
        .build()
        .map_err(io::Error::other)?;
    let deadline = Instant::now() + FEED_TIMEOUT;
    let mut latest: Option<OfficialRelease> = None;
    for page in 1..=MAX_RELEASE_PAGES {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::from(io::ErrorKind::TimedOut));
        }
        let response = client
            .get(format!(
                "https://api.github.com/repos/acourtiol/sonafolio/releases?per_page=100&page={page}"
            ))
            .timeout(remaining)
            .send()
            .map_err(io::Error::other)?;
        if page == 1 && response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response = response.error_for_status().map_err(io::Error::other)?;
        let more = response
            .headers()
            .get_all(reqwest::header::LINK)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .any(|value| value.contains("rel=\"next\""));
        let mut body = String::new();
        response
            .take(MAX_FEED_BYTES as u64 + 1)
            .read_to_string(&mut body)?;
        if body.len() > MAX_FEED_BYTES {
            return Err(invalid("The official release response is too large."));
        }
        if let Some(candidate) = newest_compatible_release(&body)?
            && latest
                .as_ref()
                .is_none_or(|current| candidate.version > current.version)
        {
            latest = Some(candidate);
        }
        if !more {
            return Ok(latest);
        }
    }
    latest
        .map(Some)
        .ok_or_else(|| invalid("The official release feed exceeds its page limit."))
}

/// Only an installed official build with a pinned release key can self-update.
pub fn self_update_supported() -> bool {
    UPDATE_KEY.is_some_and(expects_release_key)
        && (installers::Target::detect().is_some()
            || installed_locator()
                .ok()
                .flatten()
                .is_some_and(|locator| can_stage(&locator)))
}

pub fn official_offer(
    release: &OfficialRelease,
    current: &str,
    cancel: &AtomicBool,
) -> io::Result<Check> {
    if !self_update_supported() || !is_official_release_newer(release, current) {
        return Err(invalid(
            "This installation cannot upgrade to the selected release.",
        ));
    }
    if let Some(target) = installers::Target::detect() {
        return installers::check(target, &release.version, current, cancel);
    }
    let source = format!("{OFFICIAL_RELEASE_ROOT}/download/v{}", release.version);
    let result = check(&source, "", current, cancel)?;
    if result
        .offer
        .as_ref()
        .is_none_or(|offer| offer.version() != release.version.to_string())
    {
        return Err(invalid(
            "The signed update feed does not match the official release.",
        ));
    }
    Ok(result)
}

pub fn official_release_supported() -> bool {
    platform_supported()
        || cfg!(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))
}

const PACKAGE_ID: &str = "SonafolioDesktop";
const MAX_SOURCE_LENGTH: usize = 2_048;
const MAX_FEED_BYTES: usize = 2 * 1024 * 1024;
const MAX_PACKAGE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const FEED_TIMEOUT: Duration = Duration::from_secs(30);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const PACKAGE_DEADLINE: Duration = Duration::from_secs(2 * 60 * 60);
#[cfg(feature = "signed-updates")]
const UPDATE_KEY: Option<&str> = Some(env!(
    "SONAFOLIO_UPDATE_PUBLIC_KEY",
    "Signed releases need an Ed25519 public key (64 hex characters)."
));
#[cfg(not(feature = "signed-updates"))]
const UPDATE_KEY: Option<&str> = option_env!("SONAFOLIO_UPDATE_PUBLIC_KEY");

const STAGED_RECORD: &str = ".sonafolio-rust-update.json";

#[derive(Clone, Debug)]
pub struct Offer {
    source: String,
    channel: String,
    checked_current_version: String,
    asset: VelopackAsset,
    installer: Option<installers::Installer>,
}

impl Offer {
    pub fn uses_native_installer(&self) -> bool {
        self.installer.is_some()
    }

    pub fn version(&self) -> &str {
        &self.asset.Version
    }

    pub fn bytes(&self) -> u64 {
        self.asset.Size
    }
}

#[derive(Clone, Debug)]
pub struct Check {
    pub offer: Option<Offer>,
    pub staged: bool,
}

/// The release packager uses this to check the signing key against the compiled desktop binary.
pub fn expects_release_key(key: &str) -> bool {
    key.len() == 64
        && key.bytes().all(|c| c.is_ascii_hexdigit())
        && UPDATE_KEY.is_some_and(|pinned| pinned.eq_ignore_ascii_case(key))
}

/// Configure Velopack before the UI starts. Pending packages are never auto-applied at startup.
pub fn bootstrap() {
    // Velopack reads UTF-8 arguments. A command-line session path can legally
    // contain non-Unicode data on Unix.
    if std::env::args_os().any(|argument| argument.to_str().is_none()) {
        return;
    }
    velopack::VelopackApp::build()
        .set_auto_apply_on_startup(false)
        .run();
}

/// Whether this build targets one of the packaged updater platforms and architectures.
pub fn platform_supported() -> bool {
    cfg!(any(
        all(
            target_os = "windows",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "macos", target_arch = "aarch64")
    ))
}

/// Installed Sonafolio manifest version, if this executable is inside that installation.
pub fn installed_version() -> Option<String> {
    installed_locator()
        .ok()
        .flatten()
        .filter(|locator| locator.get_manifest_id() == PACKAGE_ID)
        .map(|locator| locator.get_manifest_version_full_string())
}

/// Validate Settings input without contacting the source or touching the filesystem.
/// Empty source disables checks; channel syntax is still validated.
pub fn validate_source(source: &str, channel: &str) -> io::Result<()> {
    validate_channel(channel)?;
    if source.is_empty() {
        return Ok(());
    }
    if source.len() > MAX_SOURCE_LENGTH
        || source.trim() != source
        || source.chars().any(char::is_control)
    {
        return Err(invalid(
            "The update source contains unsupported characters or is too long.",
        ));
    }
    if source.starts_with("https://") {
        let url =
            Url::parse(source).map_err(|_| invalid("Enter a valid HTTPS update directory."))?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || source.contains('\\')
            || has_unsafe_url_path(source, &url)
        {
            return Err(invalid(
                "Use an HTTPS directory without credentials, query, or fragment.",
            ));
        }
        return Ok(());
    }
    if source.contains("://") || !Path::new(source).is_absolute() {
        return Err(invalid(
            "Choose an absolute local release folder or HTTPS directory.",
        ));
    }
    Ok(())
}

pub fn check(
    source: &str,
    channel: &str,
    current_version: &str,
    cancelled: &AtomicBool,
) -> io::Result<Check> {
    validate_source(source, channel)?;
    let current = Version::parse(current_version)
        .map_err(|_| invalid("The current application version is invalid."))?;
    if source.is_empty() {
        return Ok(Check {
            offer: None,
            staged: false,
        });
    }
    check_cancelled(cancelled)?;
    let install = installed_locator()?;
    if let Some(locator) = &install
        && locator.get_manifest_id() != PACKAGE_ID
    {
        return Err(invalid("The installed package does not match Sonafolio."));
    }
    let installed_current = install
        .as_ref()
        .filter(|locator| locator.get_manifest_id() == PACKAGE_ID)
        .map(|locator| locator.get_manifest_version());
    if let Some(version) = &installed_current
        && version != &current
    {
        return Err(invalid(
            "The running app version does not match the installed package.",
        ));
    }
    let filename = feed_filename(channel)?;
    let feed = read_feed(source, &filename, cancelled)?;
    if let Some(key) = UPDATE_KEY {
        let signature = read_feed(source, &format!("{filename}.sig"), cancelled)?;
        verify_signed_feed(key, &filename, &feed, &signature)?;
    }
    let assets = parse_assets(&feed)?;
    let candidate = latest_upgrade(assets, &current)?;
    let Some(asset) = candidate else {
        return Ok(Check {
            offer: None,
            staged: false,
        });
    };
    let offer = Offer {
        source: source.to_owned(),
        channel: channel.to_owned(),
        checked_current_version: current.to_string(),
        asset,
        installer: None,
    };
    let staged = install
        .as_ref()
        .filter(|locator| can_stage(locator))
        .is_some_and(|locator| staged_matches(locator, &offer, cancelled).unwrap_or(false));
    check_cancelled(cancelled)?;
    Ok(Check {
        offer: Some(offer),
        staged,
    })
}

pub fn download(offer: &Offer, cancelled: &AtomicBool, received: &AtomicU64) -> io::Result<()> {
    if let Some(installer) = &offer.installer {
        return installer.download(offer, cancelled, received);
    }
    validate_source(&offer.source, &offer.channel)?;
    validate_asset(&offer.asset)?;
    check_cancelled(cancelled)?;
    let locator = require_installed_for_update()?;
    let current = locator.get_manifest_version();
    let checked = Version::parse(&offer.checked_current_version)
        .map_err(|_| invalid("The selected update is no longer valid."))?;
    if current != checked
        || Version::parse(&offer.asset.Version).map_or(true, |next| next <= current)
    {
        return Err(invalid(
            "The installed version changed. Check for updates again.",
        ));
    }
    let packages = ensure_packages_dir(&locator)?;
    let destination = packages.join(staged_filename(&offer.asset));
    reject_symlink_if_exists(&destination)?;
    if existing_package_matches(&destination, offer, cancelled).unwrap_or(false) {
        received.store(offer.asset.Size, Ordering::Relaxed);
        save_staged_record(&packages, offer)?;
        return Ok(());
    }
    let mut temporary = NamedTempFile::new_in(&packages)?;
    let mut hasher = Sha256::new();
    let mut written = 0u64;
    let mut consume = |chunk: &[u8]| -> io::Result<()> {
        check_cancelled(cancelled)?;
        written = written
            .checked_add(chunk.len() as u64)
            .ok_or_else(|| invalid("The update package is too large."))?;
        if written > offer.asset.Size || written > MAX_PACKAGE_BYTES {
            return Err(invalid("The downloaded package exceeds its declared size."));
        }
        temporary.write_all(chunk)?;
        hasher.update(chunk);
        received.store(written, Ordering::Relaxed);
        Ok(())
    };
    if offer.source.starts_with("https://") {
        download_remote(
            &offer.source,
            &offer.asset.FileName,
            cancelled,
            &mut consume,
        )?;
    } else {
        download_local(
            &offer.source,
            &offer.asset.FileName,
            cancelled,
            &mut consume,
        )?;
    }
    check_cancelled(cancelled)?;
    if written != offer.asset.Size
        || hex_lower(&hasher.finalize()) != offer.asset.SHA256.to_ascii_lowercase()
    {
        return Err(invalid(
            "The update package failed its size or SHA-256 check.",
        ));
    }
    temporary.as_file().sync_all()?;
    verify_package_manifest(temporary.path(), offer)?;
    check_cancelled(cancelled)?;
    // Packages with the same Velopack release filename may come from distinct
    // sources. A hash-specific path prevents one download overwriting a file
    // that another instance has already handed to the updater.
    match temporary.persist_noclobber(&destination) {
        Ok(_) => {}
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            reject_symlink_if_exists(&destination)?;
            match existing_package_matches(&destination, offer, cancelled) {
                Ok(true) => {}
                Err(problem) if problem.kind() == io::ErrorKind::Interrupted => {
                    return Err(problem);
                }
                _ => {
                    // This hash-specific path can only be populated here with
                    // these exact verified bytes. Replace a damaged cache file
                    // atomically without creating a gap for another reader.
                    check_cancelled(cancelled)?;
                    error
                        .file
                        .persist(&destination)
                        .map_err(|error| error.error)?;
                }
            }
        }
        Err(error) => return Err(error.error),
    }
    save_staged_record(&packages, offer)?;
    Ok(())
}

/// Prepare the installed Velopack updater to run after this app exits; it does not exit here.
pub fn apply(offer: &Offer, cancelled: &AtomicBool) -> io::Result<()> {
    if let Some(installer) = &offer.installer {
        return installer.apply(&offer.asset, cancelled);
    }
    validate_source(&offer.source, &offer.channel)?;
    validate_asset(&offer.asset)?;
    check_cancelled(cancelled)?;
    let locator = require_installed_for_update()?;
    let current = locator.get_manifest_version();
    let checked = Version::parse(&offer.checked_current_version)
        .map_err(|_| invalid("The selected update is no longer valid."))?;
    let target = Version::parse(&offer.asset.Version)
        .map_err(|_| invalid("The selected update version is invalid."))?;
    if current != checked || target <= current {
        return Err(invalid(
            "The installed version changed. Check for updates again.",
        ));
    }
    if !staged_matches(&locator, offer, cancelled)? {
        return Err(invalid(
            "The verified update is not staged for this source and version.",
        ));
    }
    check_cancelled(cancelled)?;
    let manager = UpdateManager::new(NoneSource {}, None, None).map_err(map_velopack)?;
    if manager.get_app_id() != PACKAGE_ID || manager.get_current_version() != current {
        return Err(invalid(
            "The running app no longer matches the staged update.",
        ));
    }
    let asset = VelopackAsset {
        FileName: staged_filename(&offer.asset),
        ..offer.asset.clone()
    };
    manager
        .wait_exit_then_apply_updates(asset, false, true, Vec::<String>::new())
        .map_err(map_velopack)
}

fn validate_channel(channel: &str) -> io::Result<()> {
    let bytes = channel.as_bytes();
    if bytes.len() > 60
        || (!bytes.is_empty()
            && (!bytes[0].is_ascii_alphanumeric()
                || bytes[1..]
                    .iter()
                    .any(|byte| !byte.is_ascii_alphanumeric() && *byte != b'-' && *byte != b'.')))
    {
        return Err(invalid(
            "Use a channel starting with a letter or number, followed by letters, numbers, '.' or '-'.",
        ));
    }
    Ok(())
}

fn has_unsafe_url_path(raw: &str, parsed: &Url) -> bool {
    let raw_path = raw
        .split_once("://")
        .map(|(_, rest)| rest.split(['?', '#']).next().unwrap_or(rest))
        .and_then(|rest| rest.find('/').map(|index| &rest[index..]))
        .unwrap_or("");
    let lower = raw_path.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") {
        return true;
    }
    parsed
        .path()
        .split('/')
        .any(|part| matches!(part, "." | ".."))
}

fn target_channel(channel: &str) -> io::Result<String> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    let suffix = Some("win-x64");
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    let suffix = Some("win-arm64");
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let suffix = Some("osx-arm64");
    #[cfg(not(any(
        all(
            target_os = "windows",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "macos", target_arch = "aarch64")
    )))]
    let suffix: Option<&str> = None;
    let suffix = suffix.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "Updates are available only for Windows x64, Windows ARM64 and macOS Apple silicon builds.",
        )
    })?;
    validate_channel(channel)?;
    if channel.is_empty() {
        Ok(suffix.to_owned())
    } else {
        Ok(format!("{channel}-{suffix}"))
    }
}

fn feed_filename(channel: &str) -> io::Result<String> {
    Ok(format!("releases.{}.json", target_channel(channel)?))
}

fn installed_locator() -> io::Result<Option<VelopackLocator>> {
    match auto_locate_app_manifest(LocationContext::FromCurrentExe) {
        Ok(locator) => Ok(Some(locator)),
        Err(_) => Ok(None),
    }
}

fn can_stage(locator: &VelopackLocator) -> bool {
    if !platform_supported() || locator.get_manifest_id() != PACKAGE_ID {
        return false;
    }
    let Ok(current_exe) = std::env::current_exe() else {
        return false;
    };
    let Ok(actual) = fs::canonicalize(current_exe) else {
        return false;
    };
    // Velopack's macOS manifest is relative to the app root, but the
    // locator's binary directory already includes Contents/MacOS.
    let main = if cfg!(target_os = "macos")
        && locator.get_manifest().main_exe == "Contents/MacOS/sonafolio-desktop"
    {
        locator.get_current_bin_dir().join("sonafolio-desktop")
    } else {
        locator.get_main_exe_path()
    };
    let Ok(installed) = fs::canonicalize(main) else {
        return false;
    };
    actual == installed && locator.get_update_path().is_file()
}

fn require_installed_for_update() -> io::Result<VelopackLocator> {
    if !platform_supported() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This platform cannot stage or apply Sonafolio app updates.",
        ));
    }
    let locator = installed_locator()?
        .ok_or_else(|| invalid("Only an installed Sonafolio build can stage or apply updates."))?;
    if !can_stage(&locator) {
        return Err(invalid(
            "Updates can only be staged by the installed Sonafolio app.",
        ));
    }
    Ok(locator)
}

fn ensure_packages_dir(locator: &VelopackLocator) -> io::Result<PathBuf> {
    let directory = locator.get_packages_dir();
    fs::create_dir_all(&directory)?;
    let canonical = fs::canonicalize(&directory)?;
    if !canonical.is_dir() {
        return Err(invalid("The Velopack package directory is unavailable."));
    }
    Ok(canonical)
}

fn read_feed(source: &str, filename: &str, cancelled: &AtomicBool) -> io::Result<Vec<u8>> {
    if source.starts_with("https://") {
        let runtime = new_runtime()?;
        runtime.block_on(async {
            let url = join_https(source, filename)?;
            let client = http_client()?;
            let response = send_cancellable(&client, url, cancelled, FEED_TIMEOUT).await?;
            read_limited(response, cancelled, MAX_FEED_BYTES, FEED_TIMEOUT).await
        })
    } else {
        let root = fs::canonicalize(source)?;
        if !root.is_dir() {
            return Err(invalid("The local update source must be a directory."));
        }
        let path = root.join(filename);
        let file = open_local_source_file(&path)?;
        let mut result = Vec::new();
        file.take((MAX_FEED_BYTES + 1) as u64)
            .read_to_end(&mut result)?;
        check_cancelled(cancelled)?;
        if result.len() > MAX_FEED_BYTES {
            return Err(invalid("The update feed exceeds the 2 MiB limit."));
        }
        Ok(result)
    }
}

fn verify_signed_feed(key: &str, filename: &str, feed: &[u8], signature: &[u8]) -> io::Result<()> {
    if key.len() != 64 || !key.bytes().all(|c| c.is_ascii_hexdigit()) || signature.len() != 64 {
        return Err(invalid("Invalid Sonafolio update key or signature."));
    }
    let mut public = [0u8; 32];
    for (index, byte) in public.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&key[index * 2..index * 2 + 2], 16)
            .map_err(|_| invalid("Invalid update key."))?;
    }
    let payload = [
        b"Sonafolio updates v1\n".as_slice(),
        filename.as_bytes(),
        b"\n",
        feed,
    ]
    .concat();
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public)
        .verify(&payload, signature)
        .map_err(|_| invalid("The Sonafolio signature for this update feed did not verify."))
}

fn parse_assets(bytes: &[u8]) -> io::Result<Vec<VelopackAsset>> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| invalid("The release feed is not valid Velopack JSON."))?;
    let assets = value
        .as_object()
        .and_then(|object| {
            object
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("assets"))
                .map(|(_, value)| value)
        })
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("The release feed has no asset list."))?;
    assets
        .iter()
        .cloned()
        .map(|asset| {
            serde_json::from_value(asset).map_err(|_| invalid("A release feed asset is malformed."))
        })
        .collect()
}

fn latest_upgrade(
    assets: Vec<VelopackAsset>,
    current: &Version,
) -> io::Result<Option<VelopackAsset>> {
    let mut candidates = Vec::new();
    for asset in assets {
        if asset.PackageId != PACKAGE_ID || !asset.Type.eq_ignore_ascii_case("Full") {
            continue;
        }
        validate_asset(&asset)?;
        let version = Version::parse(&asset.Version)
            .map_err(|_| invalid("The release feed contains an invalid package version."))?;
        if version > *current {
            candidates.push((version, asset));
        }
    }
    candidates.sort_by(|left, right| left.0.cmp(&right.0));
    if candidates.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(invalid(
            "The release feed has duplicate Sonafolio versions.",
        ));
    }
    Ok(candidates.pop().map(|(_, asset)| asset))
}

fn validate_asset(asset: &VelopackAsset) -> io::Result<()> {
    if asset.PackageId != PACKAGE_ID
        || !asset.Type.eq_ignore_ascii_case("Full")
        || asset.Size == 0
        || asset.Size > MAX_PACKAGE_BYTES
        || !safe_filename(&asset.FileName)
        || asset.SHA256.len() != 64
        || !asset.SHA256.bytes().all(|byte| byte.is_ascii_hexdigit())
        || Version::parse(&asset.Version).is_err()
        || asset.NotesMarkdown.len() > 64 * 1024
    {
        return Err(invalid(
            "The feed must provide a valid Sonafolio full package and SHA-256 pin.",
        ));
    }
    Ok(())
}

fn safe_filename(filename: &str) -> bool {
    !filename.is_empty()
        && filename.len() <= 180
        && filename != "."
        && filename != ".."
        && filename
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && filename.ends_with("-full.nupkg")
}

fn staged_filename(asset: &VelopackAsset) -> String {
    format!(
        "{PACKAGE_ID}-{}-full.nupkg",
        asset.SHA256.to_ascii_lowercase()
    )
}

fn http_client() -> io::Result<HttpClient> {
    HttpClient::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() <= 3
                && attempt.previous().first().is_some_and(|url| {
                    url.as_str()
                        .starts_with("https://github.com/acourtiol/sonafolio/releases/download/")
                })
                && runtimes::allowed_download_url(attempt.url())
            {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| io::Error::other("Could not initialize the secure update client."))
}

fn new_runtime() -> io::Result<tokio::runtime::Runtime> {
    Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| io::Error::other("Could not initialize the update worker."))
}

fn join_https(source: &str, filename: &str) -> io::Result<Url> {
    let mut base =
        Url::parse(source).map_err(|_| invalid("The HTTPS update directory is invalid."))?;
    if !base.path().ends_with('/') {
        base.set_path(&format!("{}/", base.path()));
    }
    let url = base
        .join(filename)
        .map_err(|_| invalid("The release feed URL is invalid."))?;
    if url.scheme() != "https" || url.origin() != base.origin() {
        return Err(invalid(
            "The release feed must remain on the configured HTTPS host.",
        ));
    }
    Ok(url)
}

async fn send_cancellable(
    client: &HttpClient,
    url: Url,
    cancelled: &AtomicBool,
    timeout: Duration,
) -> io::Result<Response> {
    let deadline = Instant::now() + timeout;
    let send = client.get(url).send();
    tokio::select! {
        biased;
        _ = wait_cancelled(cancelled) => Err(cancelled_error()),
        result = tokio::time::timeout_at(deadline, send) => {
            let response = result.map_err(|_| timeout_error("The update server did not respond in time."))?
                .map_err(|_| io::Error::other("Could not reach the configured update server."))?;
            validate_status(response.status())?;
            Ok(response)
        }
    }
}

async fn read_limited(
    mut response: Response,
    cancelled: &AtomicBool,
    max_bytes: usize,
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(invalid("The update feed exceeds the 2 MiB limit."));
    }
    let mut body = Vec::new();
    loop {
        let next = tokio::select! {
            biased;
            _ = wait_cancelled(cancelled) => return Err(cancelled_error()),
            result = tokio::time::timeout_at(deadline, response.chunk()) => {
                result.map_err(|_| timeout_error("Reading the update feed timed out."))?
                    .map_err(|_| io::Error::other("Could not read the update feed."))?
            }
        };
        let Some(chunk) = next else { break };
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(invalid("The update feed exceeds the 2 MiB limit."));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn download_remote(
    source: &str,
    filename: &str,
    cancelled: &AtomicBool,
    consume: &mut impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let runtime = new_runtime()?;
    runtime.block_on(async {
        let url = join_https(source, filename)?;
        let client = http_client()?;
        let mut response = send_cancellable(&client, url, cancelled, FEED_TIMEOUT).await?;
        let deadline = Instant::now() + PACKAGE_DEADLINE;
        loop {
            let next = tokio::select! {
                biased;
                _ = wait_cancelled(cancelled) => return Err(cancelled_error()),
                result = tokio::time::timeout(READ_TIMEOUT, response.chunk()) => {
                    result.map_err(|_| timeout_error("The update download stalled."))?
                        .map_err(|_| io::Error::other("Could not read the update package."))?
                }
            };
            let Some(chunk) = next else { break };
            if Instant::now() >= deadline {
                return Err(timeout_error(
                    "The update download exceeded its time limit.",
                ));
            }
            consume(&chunk)?;
        }
        Ok(())
    })
}

fn download_local(
    source: &str,
    filename: &str,
    cancelled: &AtomicBool,
    consume: &mut impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let root = fs::canonicalize(source)?;
    if !root.is_dir() {
        return Err(invalid("The local update source must be a directory."));
    }
    let path = root.join(filename);
    let mut file = open_local_source_file(&path)?;
    let mut buffer = vec![0; 128 * 1024];
    loop {
        check_cancelled(cancelled)?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            return Ok(());
        }
        consume(&buffer[..count])?;
    }
}

fn open_local_source_file(path: &Path) -> io::Result<File> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(invalid(
            "The update source must contain regular release files.",
        ));
    }
    File::open(path)
}

async fn wait_cancelled(cancelled: &AtomicBool) {
    loop {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

fn validate_status(status: StatusCode) -> io::Result<()> {
    if status.is_success() {
        Ok(())
    } else if status.is_redirection() {
        Err(invalid(
            "The update server redirected the request. Configure its final HTTPS URL.",
        ))
    } else {
        Err(io::Error::other(format!(
            "The update server returned HTTP {}.",
            status.as_u16()
        )))
    }
}

fn verify_package_manifest(path: &Path, offer: &Offer) -> io::Result<()> {
    let mut bundle = velopack::bundle::load_bundle_from_file(path)
        .map_err(|_| invalid("The downloaded file is not a valid Velopack package."))?;
    let manifest = bundle
        .read_manifest()
        .map_err(|_| invalid("The Velopack package manifest could not be read."))?;
    let expected_version =
        Version::parse(offer.version()).map_err(|_| invalid("The package version is invalid."))?;
    let expected_os = if cfg!(target_os = "windows") {
        "win"
    } else {
        "osx"
    };
    let expected_arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    };
    if manifest.id != PACKAGE_ID
        || manifest.version != expected_version
        || manifest.channel != target_channel(&offer.channel)?
        || manifest.main_exe
            != if cfg!(windows) {
                "sonafolio-desktop.exe"
            } else {
                "Contents/MacOS/sonafolio-desktop"
            }
        || !manifest.os.eq_ignore_ascii_case(expected_os)
        || !manifest
            .machine_architecture
            .eq_ignore_ascii_case(expected_arch)
    {
        return Err(invalid(
            "The Velopack package identity or target does not match this app.",
        ));
    }
    Ok(())
}

fn staged_matches(
    locator: &VelopackLocator,
    offer: &Offer,
    cancelled: &AtomicBool,
) -> io::Result<bool> {
    check_cancelled(cancelled)?;
    let packages = ensure_packages_dir(locator)?;
    let record_path = packages.join(STAGED_RECORD);
    let record: StagedRecord = match open_local_source_file(&record_path) {
        Ok(file) => serde_json::from_reader(file.take(MAX_FEED_BYTES as u64))
            .map_err(|_| invalid("The staged update record is malformed."))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if record.schema != 1
        || record.source != offer.source
        || record.channel != offer.channel
        || record.checked_current_version != offer.checked_current_version
        || !same_asset(&record.asset, &offer.asset)
    {
        return Ok(false);
    }
    let package = packages.join(staged_filename(&offer.asset));
    reject_symlink_if_exists(&package)?;
    verify_file(&package, &offer.asset, cancelled)?;
    verify_package_manifest(&package, offer)?;
    Ok(true)
}

fn save_staged_record(packages: &Path, offer: &Offer) -> io::Result<()> {
    let record = StagedRecord {
        schema: 1,
        source: offer.source.clone(),
        channel: offer.channel.clone(),
        checked_current_version: offer.checked_current_version.clone(),
        asset: offer.asset.clone(),
    };
    let bytes = serde_json::to_vec(&record)
        .map_err(|_| io::Error::other("Could not record the staged update."))?;
    let mut temporary = NamedTempFile::new_in(packages)?;
    temporary.write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(packages.join(STAGED_RECORD))
        .map_err(|error| error.error)?;
    Ok(())
}

fn same_asset(left: &VelopackAsset, right: &VelopackAsset) -> bool {
    left.PackageId == right.PackageId
        && left.Version == right.Version
        && left.Type == right.Type
        && left.FileName == right.FileName
        && left.SHA256.eq_ignore_ascii_case(&right.SHA256)
        && left.Size == right.Size
        && left.SHA1.eq_ignore_ascii_case(&right.SHA1)
}

fn existing_package_matches(
    path: &Path,
    offer: &Offer,
    cancelled: &AtomicBool,
) -> io::Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    verify_file(path, &offer.asset, cancelled)?;
    verify_package_manifest(path, offer)?;
    Ok(true)
}

fn verify_file(path: &Path, asset: &VelopackAsset, cancelled: &AtomicBool) -> io::Result<()> {
    validate_asset(asset)?;
    verify_bytes(path, asset, cancelled)
}

fn verify_bytes(path: &Path, asset: &VelopackAsset, cancelled: &AtomicBool) -> io::Result<()> {
    check_cancelled(cancelled)?;
    let metadata = fs::metadata(path)?;
    if metadata.len() != asset.Size {
        return Err(invalid(
            "The staged update package size does not match its feed pin.",
        ));
    }
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        check_cancelled(cancelled)?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    if hex_lower(&hasher.finalize()) != asset.SHA256.to_ascii_lowercase() {
        return Err(invalid(
            "The staged update package failed SHA-256 verification.",
        ));
    }
    Ok(())
}

fn reject_symlink_if_exists(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(invalid("The package destination is a symbolic link."))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        Err(cancelled_error())
    } else {
        Ok(())
    }
}

fn cancelled_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        "The update operation was cancelled.",
    )
}

fn timeout_error(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, message)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn map_velopack(_: velopack::Error) -> io::Error {
    io::Error::other("The installed Velopack updater could not prepare this update.")
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

#[derive(Serialize, Deserialize)]
struct StagedRecord {
    schema: u32,
    source: String,
    channel: String,
    checked_current_version: String,
    asset: VelopackAsset,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(package_id: &str, version: &str, filename: &str) -> VelopackAsset {
        VelopackAsset {
            PackageId: package_id.into(),
            Version: version.into(),
            Type: "Full".into(),
            FileName: filename.into(),
            SHA1: String::new(),
            SHA256: "ab".repeat(32),
            Size: 128,
            NotesMarkdown: String::new(),
            NotesHtml: String::new(),
        }
    }

    #[test]
    fn validate_packaged_feed_when_provided() {
        let Ok(source) = std::env::var("SONAFOLIO_TEST_UPDATE_FEED") else {
            return;
        };
        assert!(UPDATE_KEY.is_some());
        let cancel = AtomicBool::new(false);
        let offer = check(&source, "", "0.0.0", &cancel).unwrap().offer.unwrap();
        let package = Path::new(&source).join(&offer.asset.FileName);
        verify_file(&package, &offer.asset, &cancel).unwrap();
        verify_package_manifest(&package, &offer).unwrap();
    }

    #[test]
    fn source_validation_is_io_free_strict_and_allows_disabled() {
        assert!(validate_source("", "preview").is_ok());
        let absolute = if cfg!(windows) {
            r"C:\release folder"
        } else {
            "/tmp/releases"
        };
        assert!(validate_source(absolute, "").is_ok());
        assert!(validate_source("https://updates.example.org/releases", "preview").is_ok());
        for source in [
            "http://updates.example.org/releases",
            "https://user:pass@updates.example.org/releases",
            "https://updates.example.org/releases?token=secret",
            "https://updates.example.org/releases#frag",
            "relative/releases",
            "https://updates.example.org/a/%2e%2e/b",
        ] {
            assert!(validate_source(source, "stable").is_err(), "{source}");
        }
        for channel in [
            "../stable",
            "unstable channel",
            "-preview",
            "release_1",
            "\n",
        ] {
            assert!(validate_source("", channel).is_err(), "{channel}");
        }
    }

    #[test]
    fn feed_filename_maps_channel_and_platform() {
        #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
        {
            assert_eq!(feed_filename("").unwrap(), "releases.win-arm64.json");
            assert_eq!(
                feed_filename("preview").unwrap(),
                "releases.preview-win-arm64.json"
            );
        }
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            assert_eq!(feed_filename("").unwrap(), "releases.win-x64.json");
            assert_eq!(
                feed_filename("preview").unwrap(),
                "releases.preview-win-x64.json"
            );
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            assert_eq!(feed_filename("").unwrap(), "releases.osx-arm64.json");
            assert_eq!(
                feed_filename("preview").unwrap(),
                "releases.preview-osx-arm64.json"
            );
        }
    }

    #[test]
    fn release_selection_rejects_bad_target_assets_and_downgrades() {
        let current = Version::parse("1.2.0").unwrap();
        assert!(
            latest_upgrade(
                vec![asset(
                    PACKAGE_ID,
                    "1.1.0",
                    "SonafolioDesktop-1.1.0-full.nupkg"
                )],
                &current
            )
            .unwrap()
            .is_none()
        );
        assert!(
            latest_upgrade(
                vec![asset("AnotherApp", "9.0.0", "AnotherApp-9.0.0-full.nupkg")],
                &current
            )
            .unwrap()
            .is_none()
        );
        assert!(
            latest_upgrade(
                vec![asset(
                    PACKAGE_ID,
                    "1.3.0",
                    "../SonafolioDesktop-1.3.0-full.nupkg"
                )],
                &current
            )
            .is_err()
        );
        assert_eq!(
            latest_upgrade(
                vec![asset(
                    PACKAGE_ID,
                    "1.3.0",
                    "SonafolioDesktop-1.3.0-full.nupkg"
                )],
                &current
            )
            .unwrap()
            .unwrap()
            .Version,
            "1.3.0"
        );
    }

    #[test]
    fn malformed_feed_and_hash_are_rejected() {
        assert!(parse_assets(b"[]").is_err());
        assert!(parse_assets(br#"{"Assets":{}}"#).is_err());
        let mut invalid_hash = asset(PACKAGE_ID, "1.3.0", "SonafolioDesktop-1.3.0-full.nupkg");
        invalid_hash.SHA256 = "bad".into();
        assert!(validate_asset(&invalid_hash).is_err());
    }

    #[test]
    fn https_join_keeps_a_confined_subdirectory_and_never_switches_origin() {
        let url = join_https(
            "https://updates.example.org/releases%20directory",
            "releases.win-x64.json",
        )
        .unwrap();
        assert_eq!(
            url.origin().ascii_serialization(),
            "https://updates.example.org"
        );
        assert!(
            url.path()
                .ends_with("/releases%20directory/releases.win-x64.json")
        );
        assert!(join_https("https://updates.example.org/releases", "//elsewhere/file").is_err());
    }

    #[test]
    fn package_bytes_must_match_declared_size_and_sha256() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("SonafolioDesktop-1.3.0-full.nupkg");
        let bytes = b"synthetic package bytes";
        fs::write(&path, bytes).unwrap();
        let mut pinned = asset(PACKAGE_ID, "1.3.0", "SonafolioDesktop-1.3.0-full.nupkg");
        pinned.Size = bytes.len() as u64;
        pinned.SHA256 = hex_lower(&Sha256::digest(bytes));
        assert!(verify_file(&path, &pinned, &AtomicBool::new(false)).is_ok());
        fs::write(&path, b"tampered package bytes").unwrap();
        assert!(verify_file(&path, &pinned, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn local_package_copy_is_cancellable_and_bounded_by_asset_validation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("SonafolioDesktop-1.3.0-full.nupkg");
        fs::write(&path, b"local full package").unwrap();
        let mut copied = Vec::new();
        let cancelled = AtomicBool::new(false);
        download_local(
            directory.path().to_str().unwrap(),
            path.file_name().unwrap().to_str().unwrap(),
            &cancelled,
            &mut |chunk| {
                copied.extend_from_slice(chunk);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(copied, b"local full package");
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            download_local(
                directory.path().to_str().unwrap(),
                path.file_name().unwrap().to_str().unwrap(),
                &cancelled,
                &mut |_| Ok(())
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn cancelled_check_returns_before_source_io() {
        let cancelled = AtomicBool::new(true);
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("not-present");
        let result = check(missing.to_str().unwrap(), "", "1.0.0", &cancelled);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn unpackaged_test_executable_does_not_have_an_installation() {
        assert!(installed_version().is_none());
        #[cfg(not(any(
            all(
                target_os = "windows",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ),
            all(target_os = "macos", target_arch = "aarch64")
        )))]
        assert!(!platform_supported());
    }
}

#[cfg(test)]
mod feed_signature_tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    #[test]
    fn signatures_bind_the_channel_platform_and_exact_package_hash_list() {
        let signer = Ed25519KeyPair::from_seed_unchecked(&[17; 32]).unwrap();
        let key = signer
            .public_key()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let feed = br#"{"Assets":[]}"#;
        let name = "releases.win-x64.json";
        let payload = [
            b"Sonafolio updates v1\nreleases.win-x64.json\n".as_slice(),
            feed,
        ]
        .concat();
        let sig = signer.sign(&payload);
        verify_signed_feed(&key, name, feed, sig.as_ref()).unwrap();
        assert!(verify_signed_feed(&key, "releases.osx-arm64.json", feed, sig.as_ref()).is_err());
        assert!(verify_signed_feed(&key, name, b"{}", sig.as_ref()).is_err());
        assert!(verify_signed_feed(&key, name, feed, &[]).is_err());
    }
}
