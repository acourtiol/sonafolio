//! Bounded request delivery to the current user's desktop process.

use std::time::Duration;

const MAX_REQUEST: usize = u16::MAX as usize;
const READ_TIMEOUT: Duration = Duration::from_secs(1);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const IO_CHUNK: usize = 16 * 1024;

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
