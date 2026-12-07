use super::{Asset, Component, Recipe, fetch, invalid};
use reqwest::{Url, blocking::Client};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
    sync::atomic::AtomicBool,
    time::Duration,
};

const PUBLISHER: &str = "https://ffmpeg.martin-riedl.de";
const RELEASE_PATH: &str = "/download/macos/arm64/";
const TOOLS: [(&str, &str); 2] = [("ffmpeg", "ffmpeg.zip"), ("ffprobe", "ffprobe.zip")];

fn release_id<'a>(url: &'a Url, filename: &str) -> Option<(&'a str, u64, &'a str)> {
    if url.scheme() != "https"
        || url.host_str() != Some("ffmpeg.martin-riedl.de")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let id = url
        .path()
        .strip_prefix(RELEASE_PATH)?
        .strip_suffix(&format!("/{filename}"))?;
    let (upload, version) = id.split_once('_')?;
    let revision: u64 = upload.parse().ok()?;
    version
        .parse::<semver::Version>()
        .or_else(|_| format!("{version}.0").parse())
        .ok()?;
    (revision > 0).then_some((id, revision, version))
}

pub(super) fn discover(cancel: &AtomicBool) -> io::Result<Component> {
    let client = fetch::client()?;
    let resolver = Client::builder()
        .https_only(true)
        .user_agent("Sonafolio-runtime-updater")
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(io::Error::other)?;
    let mut matched = None;
    let mut assets = Vec::new();
    for (_, filename) in TOOLS {
        fetch::check(cancel)?;
        let redirect = resolver
            .get(format!(
                "{PUBLISHER}/redirect/latest/macos/arm64/release/{filename}"
            ))
            .send()
            .map_err(io::Error::other)?;
        if !redirect.status().is_redirection() {
            return Err(invalid("Expected a macOS FFmpeg release redirect."));
        }
        let location = redirect
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| invalid("Missing macOS FFmpeg release URL."))?;
        let url = redirect.url().join(location).map_err(io::Error::other)?;
        if release_id(&url, filename).is_none() {
            return Err(invalid("Unexpected macOS FFmpeg release URL."));
        }
        let head = client
            .head(url.clone())
            .timeout(Duration::from_secs(15))
            .send()
            .and_then(|response| response.error_for_status())
            .map_err(io::Error::other)?;
        if *head.url() != url {
            return Err(invalid("Unexpected redirect from macOS FFmpeg release."));
        }
        let Some((id, revision, version)) = release_id(head.url(), filename) else {
            return Err(invalid(
                "The macOS FFmpeg publisher returned an unexpected release URL.",
            ));
        };
        if matched
            .as_ref()
            .is_some_and(|(earlier, _, _)| earlier != id)
        {
            return Err(invalid(
                "The publisher FFmpeg and ffprobe builds do not match.",
            ));
        }
        matched = Some((id.to_owned(), revision, version.to_owned()));
        // HEAD responses use the header directly because they have no response body.
        let bytes = head
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| (1..=128 * 1024 * 1024).contains(value))
            .ok_or_else(|| invalid("Missing macOS FFmpeg archive size."))?;
        let url = head.url().to_string();
        let response = client
            .get(format!("{url}.sha256"))
            .timeout(Duration::from_secs(15))
            .send()
            .and_then(|response| response.error_for_status())
            .map_err(io::Error::other)?;
        if response.url().as_str() != format!("{url}.sha256") {
            return Err(invalid("Unexpected macOS FFmpeg checksum URL."));
        }
        let mut digest = String::new();
        response.take(257).read_to_string(&mut digest)?;
        let mut fields = digest.split_whitespace();
        let sha256 = fields
            .next()
            .filter(|value| value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit()))
            .ok_or_else(|| invalid("Invalid macOS FFmpeg publisher checksum."))?;
        if digest.len() > 256 || fields.next() != Some(filename) || fields.next().is_some() {
            return Err(invalid("The publisher checksum names a different file."));
        }
        assets.push(Asset {
            url,
            bytes,
            sha256: sha256.to_owned(),
        });
    }

    let (_, revision, version) =
        matched.ok_or_else(|| invalid("No macOS FFmpeg release found."))?;
    Ok(Component {
        id: "media-ffmpeg",
        version,
        revision,
        entry: "ffmpeg",
        recipe: Recipe::MacosMedia(assets),
    })
}

pub(super) fn prepare(
    client: &Client,
    stage: &Path,
    assets: &[Asset],
    cancel: &AtomicBool,
    progress: &mut fetch::Progress<'_>,
) -> io::Result<()> {
    for ((tool, filename), asset) in TOOLS.into_iter().zip(assets) {
        let archive = stage.join(filename);
        fetch::download(client, asset, &archive, cancel, progress)?;
        let mut zip = zip::ZipArchive::new(File::open(&archive)?).map_err(io::Error::other)?;
        if zip.len() != 1 {
            return Err(invalid("Expected one executable in the publisher archive."));
        }
        let mut member = zip.by_name(tool).map_err(io::Error::other)?;
        if !member.is_file()
            || member
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
            || !(1..=128 * 1024 * 1024).contains(&member.size())
        {
            return Err(invalid("Invalid executable in the publisher archive."));
        }
        let size = member.size();
        let output = stage.join(tool);
        fetch::copy_item(&mut member, &output, size, cancel)?;
        drop(member);
        drop(zip);
        fs::remove_file(archive)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(output, fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_arm_release_must_be_an_immutable_publisher_asset() {
        let path = "/download/macos/arm64/1795207104_9.1/ffprobe.zip";
        assert_eq!(
            release_id(
                &Url::parse(&format!("{PUBLISHER}{path}")).unwrap(),
                "ffprobe.zip"
            ),
            Some(("1795207104_9.1", 1_795_207_104, "9.1"))
        );
        assert!(
            release_id(
                &Url::parse(&format!("https://example.com{path}")).unwrap(),
                "ffprobe.zip"
            )
            .is_none()
        );
        assert!(
            release_id(
                &Url::parse(&format!("{PUBLISHER}{path}")).unwrap(),
                "ffmpeg.zip"
            )
            .is_none()
        );
    }
}
