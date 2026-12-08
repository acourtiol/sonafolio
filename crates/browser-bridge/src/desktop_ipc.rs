//! Bounded request delivery to the current user's desktop process.

use std::time::Duration;

const MAX_REQUEST: usize = u16::MAX as usize;
const READ_TIMEOUT: Duration = Duration::from_secs(1);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const IO_CHUNK: usize = 16 * 1024;

#[cfg(unix)]
pub(crate) fn private_directory() -> std::io::Result<std::path::PathBuf> {
    use std::{
        fs::{self, DirBuilder},
        io,
        os::unix::fs::{DirBuilderExt, MetadataExt},
        path::Path,
    };

    let user = unsafe { libc::geteuid() };
    let directory = Path::new("/tmp").join(format!(".sonafolio-desktop-{user}"));
    match DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(&directory)?;
    if !metadata.is_dir() || metadata.uid() != user || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The desktop socket directory must be private to this user.",
        ));
    }
    Ok(directory)
}

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::{Service, exchange, send};
#[cfg(windows)]
pub use windows::{Service, exchange, send};

fn packet_header(bytes: &[u8]) -> std::io::Result<[u8; 4]> {
    if bytes.is_empty() || bytes.len() > crate::MAXIMUM_MESSAGE_BYTES {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok((bytes.len() as u32).to_le_bytes())
}

#[cfg(windows)]
fn write_packet(stream: &mut impl std::io::Write, bytes: &[u8]) -> std::io::Result<()> {
    stream.write_all(&packet_header(bytes)?)?;
    for block in bytes.chunks(IO_CHUNK) {
        stream.write_all(block)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_roundtrips_beyond_the_shortcut_message_limit() {
        let endpoint = format!("companion-rpc-test-{}", uuid::Uuid::new_v4());
        let _listener = Service::bind_rpc(&endpoint, |data| data.to_vec()).unwrap();
        let data = vec![b'a'; 128 * 1024];
        assert_eq!(exchange(&endpoint, &data).unwrap(), data);
    }
}
