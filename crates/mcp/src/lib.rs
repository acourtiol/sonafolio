//! Opt-in, read-only MCP access to a local recording library.
pub mod audit;
mod catalog;
pub mod cli;
pub mod consent;
mod corpus;
#[cfg(test)]
mod corpus_tests;
pub mod protocol;
mod semantic;
mod tools;

pub use consent::{Client, Consent};
pub use corpus::Corpus;
pub use semantic::SemanticConfig;

use std::{
    fs::{self, File, Metadata, OpenOptions},
    io,
    path::{Path, PathBuf},
};

const MAX_FILE_BYTES: u64 = 1024 * 1024;

pub(crate) fn canonical_root(root: &Path) -> io::Result<PathBuf> {
    let metadata = fs::symlink_metadata(root)?;
    reject_link(&metadata)?;
    if !metadata.is_dir() {
        return Err(invalid("The selected storage root is not a directory."));
    }
    let root = root.canonicalize()?;
    for location in root.ancestors() {
        match fs::symlink_metadata(location.join("library-id")) {
            Ok(_) => return Err(invalid("Choose a local recording library for MCP access.")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(root)
}

pub(crate) fn ensure_child_dir(parent: &Path, name: &str, create: bool) -> io::Result<PathBuf> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Err(invalid("Invalid MCP storage path."));
    }
    let path = parent.join(name);
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound && create => {
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(race) if race.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(&path)?;
    reject_link(&metadata)?;
    if !metadata.is_dir() {
        return Err(invalid("An MCP storage folder is not a directory."));
    }
    let canonical = path.canonicalize()?;
    if !canonical.starts_with(parent) {
        return Err(invalid("An MCP storage folder escapes the selected root."));
    }
    Ok(canonical)
}

pub(crate) fn validate_existing_file(path: &Path, max_bytes: u64) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => validate_file_metadata(&metadata, max_bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) fn open_regular_file(path: &Path, max_bytes: u64) -> io::Result<File> {
    let metadata = fs::symlink_metadata(path)?;
    validate_file_metadata(&metadata, max_bytes)?;
    let file = OpenOptions::new().read(true).open(path)?;
    validate_file_metadata(&file.metadata()?, max_bytes)?;
    validate_file_metadata(&fs::symlink_metadata(path)?, max_bytes)?;
    Ok(file)
}

pub(crate) fn open_lock(path: &Path) -> io::Result<File> {
    validate_existing_file(path, 0)?;
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    reject_link(&metadata)?;
    if !metadata.is_file() {
        return Err(invalid("The MCP lock path is not a regular file."));
    }
    let path_metadata = fs::symlink_metadata(path)?;
    validate_file_metadata(&path_metadata, 0)?;
    file.lock()?;
    Ok(file)
}

pub(crate) fn validate_file_metadata(metadata: &Metadata, max_bytes: u64) -> io::Result<()> {
    reject_link(metadata)?;
    if !metadata.file_type().is_file() || metadata.len() > max_bytes {
        return Err(invalid("The MCP file has an invalid type or size."));
    }
    Ok(())
}

pub(crate) fn reject_link(metadata: &Metadata) -> io::Result<()> {
    if metadata.file_type().is_symlink() || is_windows_reparse_point(metadata) {
        return Err(invalid("MCP storage paths cannot be symbolic links."));
    }
    Ok(())
}

#[cfg(windows)]
fn is_windows_reparse_point(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_windows_reparse_point(_: &Metadata) -> bool {
    false
}

pub(crate) fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
