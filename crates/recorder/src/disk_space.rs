//! Disk-space safeguards for live recording.

use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) const START_FLOOR_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub(crate) const WARN_FLOOR_BYTES: u64 = 1024 * 1024 * 1024;
pub(crate) const STOP_FLOOR_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(30);
pub(crate) const LOW_DISK_SPACE_MARKER: &str =
    "low disk space while recording - the remainder of this session may be incomplete";
pub(crate) const STOPPED_FOR_LOW_DISK_MARKER: &str =
    "recording stopped to protect the saved session from low disk space";
pub(crate) const STOPPED_FOR_LOW_DISK_NOTICE: &str =
    "Recording stopped because disk space is critically low. The captured meeting was saved.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiskSpaceAction {
    None,
    Warn,
    Stop,
}

/// Stateful once-per-crossing warning policy. Failed probes leave the previous state unchanged.
#[derive(Debug, Default)]
pub(crate) struct DiskSpaceGuard {
    warned: bool,
}

impl DiskSpaceGuard {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn on_poll(&mut self, free_bytes: Option<u64>) -> DiskSpaceAction {
        let Some(free_bytes) = free_bytes else {
            return DiskSpaceAction::None;
        };
        if free_bytes >= WARN_FLOOR_BYTES {
            self.warned = false;
            return DiskSpaceAction::None;
        }
        if free_bytes <= STOP_FLOOR_BYTES {
            self.warned = true;
            return DiskSpaceAction::Stop;
        }
        if self.warned {
            return DiskSpaceAction::None;
        }
        self.warned = true;
        DiskSpaceAction::Warn
    }

    pub(crate) fn refusal_for(free_bytes: Option<u64>, floor_bytes: u64) -> Option<String> {
        let free = free_bytes?;
        (free < floor_bytes).then(|| {
            format!(
                "Not enough free disk space to record: {} MB free, {} MB needed. Free space on the drive holding your Sonafolio folder and try again.",
                free / (1024 * 1024),
                floor_bytes / (1024 * 1024),
            )
        })
    }

    pub(crate) fn start_refusal(root: &Path) -> Option<String> {
        Self::refusal_for(available_bytes(root).ok(), START_FLOOR_BYTES)
    }
}

/// Query the available-to-current-user space for the filesystem containing `path`. If the
/// configured recording folder has not been created yet, use its nearest existing parent.
pub fn available_bytes(path: &Path) -> io::Result<u64> {
    let path = existing_directory(path)?;
    platform_available_bytes(&path)
}

fn existing_directory(path: &Path) -> io::Result<PathBuf> {
    let mut candidate = path.to_path_buf();
    loop {
        match std::fs::metadata(&candidate) {
            Ok(metadata) if metadata.is_dir() => return candidate.canonicalize(),
            Ok(_) => {
                candidate = candidate
                    .parent()
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, "No existing parent directory.")
                    })?
                    .to_path_buf();
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                candidate = candidate.parent().ok_or(error)?.to_path_buf();
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(unix)]
fn platform_available_bytes(path: &Path) -> io::Result<u64> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Invalid recording path."))?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: path is a NUL-terminated C string and stats points to writable storage of the
    // platform-defined statvfs size.
    let result = unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs returned success and initialized the output struct.
    let stats = unsafe { stats.assume_init() };
    if stats.f_frsize == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Filesystem returned an invalid block size.",
        ));
    }
    let available = (stats.f_bavail as u128) * (stats.f_frsize as u128);
    Ok(available.min(u128::from(u64::MAX)) as u64)
}

#[cfg(windows)]
fn platform_available_bytes(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;

    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0u64;
    // SAFETY: path is NUL-terminated UTF-16, and the output pointer references a live u64.
    let success = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(available)
    }
}

#[cfg(not(any(unix, windows)))]
fn platform_available_bytes(_: &Path) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Disk space probing is not supported on this platform.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_floor_is_inclusive_and_unavailable_probes_allow_recording() {
        assert!(DiskSpaceGuard::refusal_for(None, START_FLOOR_BYTES).is_none());
        assert!(DiskSpaceGuard::refusal_for(Some(START_FLOOR_BYTES), START_FLOOR_BYTES).is_none());
        let refusal = DiskSpaceGuard::refusal_for(Some(START_FLOOR_BYTES - 1), START_FLOOR_BYTES)
            .expect("one byte below the floor must refuse");
        assert!(refusal.contains("2048 MB needed"));
        assert!(refusal.contains("2047 MB free"));
    }

    #[test]
    fn low_space_warns_once_rearms_on_recovery_and_ignores_failed_probes() {
        let mut guard = DiskSpaceGuard::new();
        assert_eq!(guard.on_poll(None), DiskSpaceAction::None);
        assert_eq!(
            guard.on_poll(Some(WARN_FLOOR_BYTES - 1)),
            DiskSpaceAction::Warn
        );
        assert_eq!(guard.on_poll(Some(STOP_FLOOR_BYTES)), DiskSpaceAction::Stop);
        assert_eq!(guard.on_poll(None), DiskSpaceAction::None);
        assert_eq!(guard.on_poll(Some(WARN_FLOOR_BYTES)), DiskSpaceAction::None);
        assert_eq!(guard.on_poll(Some(WARN_FLOOR_BYTES)), DiskSpaceAction::None);
        assert_eq!(
            guard.on_poll(Some(WARN_FLOOR_BYTES - 1)),
            DiskSpaceAction::Warn
        );
    }

    #[test]
    fn critical_space_requests_clean_stop_at_the_floor() {
        let mut guard = DiskSpaceGuard::new();
        assert_eq!(guard.on_poll(None), DiskSpaceAction::None);
        assert_eq!(
            guard.on_poll(Some(STOP_FLOOR_BYTES + 1)),
            DiskSpaceAction::Warn
        );
        assert_eq!(guard.on_poll(Some(STOP_FLOOR_BYTES)), DiskSpaceAction::Stop);
        assert_eq!(guard.on_poll(Some(0)), DiskSpaceAction::Stop);
    }

    #[test]
    fn available_space_uses_an_existing_parent_for_a_new_recording_folder() {
        let root = tempfile::tempdir().unwrap();
        let future = root.path().join("not-created-yet").join("sessions");
        let bytes = available_bytes(&future).unwrap();
        assert!(bytes > 0);
    }
}
