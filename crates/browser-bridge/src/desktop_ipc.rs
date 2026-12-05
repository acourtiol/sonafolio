//! Bounded request delivery to the current user's desktop process.

use std::time::Duration;

const MAX_REQUEST: usize = u16::MAX as usize;
const READ_TIMEOUT: Duration = Duration::from_secs(1);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::{Service, exchange, send};
#[cfg(windows)]
pub use windows::{Service, exchange, send};

fn write_packet(stream: &mut impl std::io::Write, bytes: &[u8]) -> std::io::Result<()> {
    if bytes.is_empty() || bytes.len() > crate::MAXIMUM_MESSAGE_BYTES {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
    // Darwin can reject a single stream write larger than its socket buffer.
    for block in bytes.chunks(16 * 1024) {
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
