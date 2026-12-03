use super::{Invocation, QueuedInvocation, enqueue, sanitize_name};
use crate::preferences::preference_file;
use localscribe_browser_bridge::desktop_ipc;
use sha2::{Digest, Sha256};
use std::{io, path::PathBuf, sync::mpsc::SyncSender};

const PATH_REQUEST: u8 = 0;

pub(crate) fn listen(
    profile: &str,
    sender: SyncSender<QueuedInvocation>,
) -> io::Result<desktop_ipc::Service> {
    desktop_ipc::Service::bind(profile, move |bytes| {
        decode(bytes).is_some_and(|request| enqueue(&sender, request))
    })
}

pub(crate) fn forward(profile: &str, request: &Invocation) -> io::Result<()> {
    desktop_ipc::send(profile, &encode(request)?)
}

pub(crate) fn profile_name() -> Option<String> {
    let path = preference_file()?;
    #[cfg(windows)]
    let digest = Sha256::digest(path.as_os_str().to_string_lossy().to_ascii_lowercase());
    #[cfg(unix)]
    let digest = {
        use std::os::unix::ffi::OsStrExt;
        Sha256::digest(path.as_os_str().as_bytes())
    };
    Some(format!("Desktop-{}", hex::encode(digest)))
}

fn encode(request: &Invocation) -> io::Result<Vec<u8>> {
    let Invocation::OpenPath(path) = request else {
        return serde_json::to_vec(request).map_err(io::Error::other);
    };
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut bytes = vec![PATH_REQUEST];
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        bytes.extend(path.as_os_str().encode_wide().flat_map(u16::to_le_bytes));
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        bytes.extend_from_slice(path.as_os_str().as_bytes());
    }
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> Option<Invocation> {
    if let Some(path) = bytes.strip_prefix(&[PATH_REQUEST]) {
        let path = decode_path(path)?;
        return path.is_absolute().then_some(Invocation::OpenPath(path));
    }
    match serde_json::from_slice::<Invocation>(bytes).ok()? {
        Invocation::Start(Some(name)) => Some(Invocation::Start(sanitize_name(&name))),
        request => Some(request),
    }
}

#[cfg(windows)]
fn decode_path(bytes: &[u8]) -> Option<PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    let (units, trailing) = bytes.as_chunks::<2>();
    if !trailing.is_empty() {
        return None;
    }
    let units = units
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect::<Vec<_>>();
    (!units.contains(&0)).then(|| PathBuf::from(OsString::from_wide(&units)))
}

#[cfg(unix)]
fn decode_path(bytes: &[u8]) -> Option<PathBuf> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    (!bytes.contains(&0)).then(|| PathBuf::from(OsStr::from_bytes(bytes)))
}

#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) fn file_url(input: &str) -> Option<Invocation> {
    let (scheme, address) = input.split_once("://")?;
    if input.len() > u16::MAX as usize || !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    let (host, _) = address.split_once('/')?;
    if (!host.is_empty() && !host.eq_ignore_ascii_case("localhost")) || address.contains(['?', '#'])
    {
        return None;
    }
    let bytes = percent_encoding::percent_decode_str(&address[host.len()..]).collect::<Vec<_>>();
    let path = decode_path(&bytes)?;
    path.is_absolute().then_some(Invocation::OpenPath(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_open_paths_and_existing_links_round_trip() {
        #[cfg(windows)]
        let path = PathBuf::from(r"C:\Users\Demo\Réunion archive");
        #[cfg(unix)]
        let path = PathBuf::from("/tmp/Réunion archive");
        let request = Invocation::OpenPath(path);
        assert_eq!(decode(&encode(&request).unwrap()), Some(request));
        assert_eq!(decode(b"\"Stop\""), Some(Invocation::Stop));
        assert_eq!(
            decode("{\"Start\":\"A☃B\"}".as_bytes()),
            Some(Invocation::Start(Some("A B".into())))
        );
        assert!(encode(&Invocation::OpenPath(PathBuf::from("relative"))).is_err());
        assert!(decode(&[PATH_REQUEST]).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn finder_file_urls_are_local_and_decode_exact_paths() {
        assert_eq!(
            file_url("file:///tmp/R%C3%A9union%20a%23b"),
            Some(Invocation::OpenPath(PathBuf::from("/tmp/Réunion a#b")))
        );
        assert_eq!(
            file_url("file://localhost/tmp/session"),
            Some(Invocation::OpenPath(PathBuf::from("/tmp/session")))
        );
        assert!(file_url("file://a-server/tmp/session").is_none());
        assert!(file_url("file:///tmp/null%00suffix").is_none());
    }
}
