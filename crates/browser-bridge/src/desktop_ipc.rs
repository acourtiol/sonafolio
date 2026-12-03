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
pub use unix::{Service, send};
#[cfg(windows)]
pub use windows::{Service, send};
