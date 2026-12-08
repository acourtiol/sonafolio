use super::{Asset, invalid};
use reqwest::{Url, blocking::Client, redirect::Policy};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub(super) fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Runtime download cancelled.",
        ));
    }
    Ok(())
}

fn trusted(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(443)
        && matches!(
            url.host_str(),
            Some(
                "pypi.org"
                    | "files.pythonhosted.org"
                    | "www.python.org"
                    | "ffmpeg.martin-riedl.de"
                    | "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
                    | "raw.githubusercontent.com"
            )
        )
}

fn publisher_redirect() -> Policy {
    Policy::custom(|attempt| {
        if attempt.previous().len() < 5 && trusted(attempt.url()) {
            attempt.follow()
        } else {
            attempt.error("Unexpected runtime download redirect")
        }
    })
}

pub(super) fn client() -> io::Result<Client> {
    Client::builder()
        .user_agent("Sonafolio-runtime-updater")
        .https_only(true)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(180))
        .redirect(publisher_redirect())
        .build()
        .map_err(io::Error::other)
}

pub(super) fn metadata<T: DeserializeOwned>(
    client: &Client,
    url: &str,
    cancel: &AtomicBool,
) -> io::Result<T> {
    check(cancel)?;
    let response = client
        .get(url)
        .timeout(Duration::from_secs(15))
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(io::Error::other)?;
    const LIMIT: u64 = 20 * 1024 * 1024;
    let mut body = Vec::new();
    response.take(LIMIT + 1).read_to_end(&mut body)?;
    if body.len() as u64 > LIMIT {
        return Err(invalid("Publisher metadata is too large"));
    }
    check(cancel)?;
    serde_json::from_slice(&body).map_err(io::Error::other)
}

pub(super) struct Progress<'a> {
    pub total: u64,
    pub received: u64,
    pub report: &'a dyn Fn(crate::runtimes::InstallProgress),
}

impl Progress<'_> {
    pub fn report_download(&self, bytes: u64) {
        (self.report)(crate::runtimes::InstallProgress::Downloading {
            received: self.received + bytes,
            total: self.total,
        });
    }
}

pub(super) fn download(
    _client: &Client,
    asset: &Asset,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &mut Progress<'_>,
) -> io::Result<()> {
    check(cancel)?;
    let url = Url::parse(&asset.url).map_err(io::Error::other)?;
    if !trusted(&url)
        || asset.bytes == 0
        || asset.bytes > 512 * 1024 * 1024
        || asset.sha256.len() != 64
        || !asset.sha256.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err(invalid("Invalid upstream runtime archive metadata"));
    }
    progress.report_download(0);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (received, digest) = runtime.block_on(async {
        let client = reqwest::Client::builder()
            .user_agent("Sonafolio-runtime-updater")
            .https_only(true)
            .connect_timeout(Duration::from_secs(8))
            .read_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(2 * 60 * 60))
            .redirect(publisher_redirect())
            .build().map_err(io::Error::other)?;
        let mut response = client.get(url).send().await.and_then(|r| r.error_for_status()).map_err(io::Error::other)?;
        if response.content_length().is_some_and(|size| size != asset.bytes) {
            return Err(invalid("Runtime archive size changed"));
        }
        let mut file = File::create_new(dest)?;
        let mut digest = Sha256::new();
        let mut received = 0;
        loop {
            let chunk = tokio::select! {
                chunk = response.chunk() => chunk.map_err(io::Error::other)?,
                () = async {
                    while !cancel.load(Ordering::Acquire) {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                } => return Err(io::Error::new(io::ErrorKind::Interrupted, "Runtime download cancelled.")),
            };
            let Some(chunk) = chunk else { break };
            received += chunk.len() as u64;
            if received > asset.bytes {
                return Err(invalid("Runtime archive exceeds its published size"));
            }
            file.write_all(&chunk)?;
            digest.update(&chunk);
            progress.report_download(received);
        }
        file.sync_all()?;
        Ok((received, digest))
    })?;
    (progress.report)(crate::runtimes::InstallProgress::Verifying);
    if received != asset.bytes
        || !hex::encode(digest.finalize()).eq_ignore_ascii_case(&asset.sha256)
    {
        return Err(invalid(
            "Runtime archive failed publisher SHA-256 verification",
        ));
    }
    progress.received += received;
    (progress.report)(crate::runtimes::InstallProgress::Extracting);
    Ok(())
}

pub(super) fn copy_item(
    from: &mut impl Read,
    dest: &Path,
    size: u64,
    cancel: &AtomicBool,
) -> io::Result<()> {
    std::fs::create_dir_all(
        dest.parent()
            .ok_or_else(|| invalid("Missing destination"))?,
    )?;
    let mut file = File::create_new(dest)?;
    let mut left = size;
    let mut buf = vec![0; 64 * 1024];
    while left > 0 {
        check(cancel)?;
        let n = from.take(left).read(&mut buf)?;
        if n == 0 {
            return Err(invalid("Truncated archive member"));
        }
        file.write_all(&buf[..n])?;
        left -= n as u64;
    }
    if from.read(&mut buf[..1])? != 0 {
        return Err(invalid("Archive member exceeds its declared size"));
    }
    Ok(())
}
