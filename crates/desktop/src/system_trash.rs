//! Recoverable removal through the platform's native trash facility.
//!
//! This intentionally has no filesystem-delete fallback. In particular, the
//! Windows implementation opts in to `FOFX_RECYCLEONDELETE` and rejects
//! volumes for which the Shell cannot provide the local Recycle Bin contract.

use std::io;
use std::path::Path;
#[cfg(any(windows, target_os = "macos"))]
use std::path::PathBuf;

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn available() -> bool {
    true
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn available() -> bool {
    false
}

#[cfg(target_os = "macos")]
pub(super) fn move_to_trash(path: &Path) -> io::Result<()> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};

    let path = validated_directory(path)?;
    let path_text = path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "The selected path cannot be represented as a native file URL.",
        )
    })?;
    let path_string = NSString::from_str(path_text);
    let url = NSURL::fileURLWithPath_isDirectory(&path_string, true);
    let manager = NSFileManager::defaultManager();
    manager
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|error| {
            io::Error::other(format!(
                "macOS could not move this directory to Trash: {}",
                error.localizedDescription()
            ))
        })
}

#[cfg(windows)]
pub(super) fn move_to_trash(path: &Path) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumePathNameW};
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::Win32::UI::Shell::{
        FOF_WANTNUKEWARNING, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IShellItem,
        SHCreateItemFromParsingName,
    };
    use windows::core::PCWSTR;

    let path = validated_directory(path)?;
    let shell_path = shell_dos_path(&path)?;
    let path_wide = wide_nul(shell_path.as_os_str());

    // Shell recycling is not reliably available on remote, optical, removable,
    // or unknown volumes. Fail closed instead of allowing Shell policy to
    // decide whether a delete can be made permanent.
    let mut volume = [0u16; 32_768];
    unsafe { GetVolumePathNameW(PCWSTR(path_wide.as_ptr()), &mut volume) }
        .map_err(|error| win_error("Could not identify the selected directory's volume", error))?;
    let volume_type = unsafe { GetDriveTypeW(PCWSTR(volume.as_ptr())) };
    const DRIVE_FIXED: u32 = 3;
    if volume_type != DRIVE_FIXED {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Moving this directory to the Recycle Bin is supported only on a local fixed drive.",
        ));
    }
    let volume_text = String::from_utf16_lossy(
        &volume[..volume.iter().position(|v| *v == 0).unwrap_or(volume.len())],
    );
    if is_volume_root(&shell_path, Path::new(&volume_text)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A drive root cannot be moved to the Recycle Bin.",
        ));
    }

    // Shell COM interfaces require an apartment. Do not continue when another
    // COM apartment already owns this thread, since changing its mode is not
    // safe and the caller can retry on an appropriate UI thread.
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    initialized
        .ok()
        .map_err(|error| win_error("Could not initialize the Windows Shell apartment", error))?;
    let _apartment = ComApartment;

    let item: IShellItem = unsafe {
        SHCreateItemFromParsingName(PCWSTR(path_wide.as_ptr()), None).map_err(|error| {
            win_error(
                "Could not open the selected directory in the Windows Shell",
                error,
            )
        })?
    };
    let operation: IFileOperation = unsafe {
        CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
            .map_err(|error| win_error("Could not create the Windows recycle operation", error))?
    };
    // FOFX_RECYCLEONDELETE is the explicit Shell contract for sending deleted
    // items to the Recycle Bin. Never retry without it or use FOF_ALLOWUNDO.
    unsafe {
        operation
            .SetOperationFlags(FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING)
            .map_err(|error| win_error("Could not require Recycle Bin handling", error))?;
        operation
            .DeleteItem(&item, None)
            .map_err(|error| win_error("Could not queue the directory for recycling", error))?;
        operation.PerformOperations().map_err(|error| {
            win_error(
                "Windows could not move the directory to the Recycle Bin",
                error,
            )
        })?;
        if operation
            .GetAnyOperationsAborted()
            .map_err(|error| win_error("Could not verify the recycle operation", error))?
            .as_bool()
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Windows canceled the Recycle Bin operation.",
            ));
        }
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn move_to_trash(_path: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Moving directories to system Trash is not supported on this platform.",
    ))
}

#[cfg(target_os = "macos")]
fn validated_directory(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The selected directory path must be absolute.",
        ));
    }
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The selected path must be an existing directory, not a link or file.",
        ));
    }
    let canonical = std::fs::canonicalize(path)?;
    if !std::fs::metadata(&canonical)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The selected path is not a directory.",
        ));
    }
    if canonical.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A filesystem root cannot be moved to Trash.",
        ));
    }
    Ok(canonical)
}

#[cfg(windows)]
fn wide_nul(value: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    value.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn shell_dos_path(canonical: &Path) -> io::Result<PathBuf> {
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
    };

    // Rust canonicalize returns a verbatim filesystem path. The Shell namespace
    // parser expects a normal DOS drive path for a local file.
    let units: Vec<_> = canonical.as_os_str().encode_wide().collect();
    let dos = units.strip_prefix(&[92, 92, 63, 92]).unwrap_or(&units);
    if !matches!(dos, [drive, 58, 92, ..] if matches!(drive, 65..=90 | 97..=122)) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The Recycle Bin requires a local drive path.",
        ));
    }
    Ok(PathBuf::from(OsString::from_wide(dos)))
}

#[cfg(windows)]
fn same_windows_path(left: &Path, right: &Path) -> bool {
    fn normalized(path: &Path) -> String {
        path.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_ascii_lowercase()
    }
    normalized(left) == normalized(right)
}

#[cfg(windows)]
fn is_volume_root(path: &Path, volume: &Path) -> bool {
    same_windows_path(path, volume)
}

#[cfg(windows)]
struct ComApartment;

#[cfg(windows)]
impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
}

#[cfg(windows)]
fn win_error(context: &str, error: windows::core::Error) -> io::Error {
    io::Error::other(format!("{context}: {error}"))
}

#[cfg(windows)]
fn validated_directory(path: &Path) -> io::Result<PathBuf> {
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, GetFileAttributesW,
        INVALID_FILE_ATTRIBUTES,
    };
    use windows::core::PCWSTR;

    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The selected directory path must be absolute.",
        ));
    }
    let requested = wide_nul(path.as_os_str());
    let attributes = unsafe { GetFileAttributesW(PCWSTR(requested.as_ptr())) };
    if attributes == INVALID_FILE_ATTRIBUTES {
        return Err(io::Error::last_os_error());
    }
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || attributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The selected path must be an existing directory, not a link or reparse point.",
        ));
    }
    let canonical = std::fs::canonicalize(path)?;
    if !std::fs::metadata(&canonical)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The selected path is not a directory.",
        ));
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn unsupported_platform_fails_without_touching_path() {
        let path = Path::new("/a/does/not/need/to/exist");
        assert!(!available());
        assert_eq!(
            move_to_trash(path).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn rejects_relative_and_link_paths() {
        assert_eq!(
            validated_directory(Path::new("relative-directory"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        #[cfg(unix)]
        {
            let temp = tempfile::tempdir().unwrap();
            let link = temp.path().join("link");
            std::os::unix::fs::symlink(temp.path(), &link).unwrap();
            assert_eq!(
                validated_directory(&link).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn rejects_filesystem_root() {
        assert_eq!(
            validated_directory(Path::new("/")).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[cfg(windows)]
    #[test]
    fn rejects_root_path_before_shell_operation() {
        use windows::Win32::Storage::FileSystem::GetVolumePathNameW;
        use windows::core::PCWSTR;

        let current = std::env::current_dir().unwrap();
        let wide = wide_nul(current.as_os_str());
        let mut volume = [0u16; 32_768];
        unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut volume) }.unwrap();
        let volume_text = String::from_utf16_lossy(
            &volume[..volume.iter().position(|v| *v == 0).unwrap_or(volume.len())],
        );
        let volume_root = Path::new(&volume_text);
        assert!(is_volume_root(volume_root, volume_root));
        assert!(!is_volume_root(&current, volume_root));
    }
}
