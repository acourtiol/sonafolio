//! Immutable, content-addressed snapshots for a user-selected shared folder.
//! Publishing a revision does not imply that a sync provider has uploaded it.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Revision {
    pub schema_version: u32,
    pub library_id: Uuid,
    pub item_id: Uuid,
    pub revision_id: Uuid,
    pub parents: Vec<Uuid>,
    pub files: BTreeMap<String, String>,
}

pub struct Library {
    root: PathBuf,
    pub library_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingCopy {
    pub path: PathBuf,
    pub parent: Uuid,
    pub existing: bool,
}

#[derive(Clone)]
pub struct SessionRevision {
    pub item_id: Uuid,
    pub revision_id: Uuid,
    pub title: String,
    pub has_conflict: bool,
}

#[derive(Default)]
pub struct SessionCatalog {
    pub revisions: Vec<SessionRevision>,
    pub pending_items: usize,
}

/// A plain-text comment attached to one immutable shared revision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevisionFeedback {
    pub id: Uuid,
    pub revision_id: Uuid,
    pub created_at_unix_ms: u64,
    pub text: String,
}

const MAX_FEEDBACK_BYTES: usize = 16 * 1024;
const MAX_FEEDBACK_JSON_BYTES: usize = 6 * MAX_FEEDBACK_BYTES + 1024;

#[derive(Serialize, Deserialize)]
struct SharedCopy {
    item_id: Uuid,
    parent: Option<Uuid>,
    #[serde(default)]
    pending: Option<PendingRevision>,
}

#[derive(Clone, Serialize, Deserialize)]
struct PendingRevision {
    revision_id: Uuid,
    parent: Option<Uuid>,
    files: BTreeMap<String, String>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn publish_marker(root: &Path) -> io::Result<Library> {
    let id = Uuid::new_v4();
    let mut staged = tempfile::NamedTempFile::new_in(root)?;
    writeln!(staged, "{id}")?;
    staged.as_file().sync_all()?;
    let marker = root.join("library-id");
    staged
        .persist_noclobber(&marker)
        .map_err(|error| error.error)?;
    Ok(Library::new(root, id))
}

fn connect_lock(root: &Path) -> io::Result<File> {
    let mut hash = Sha256::new();
    hash.update(root.as_os_str().to_string_lossy().to_lowercase().as_bytes());
    let key = hex::encode(hash.finalize());
    let path = std::env::temp_dir().join(format!("sonafolio-library-connect-{key}.lock"));
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(path)?;
    lock.lock()?;
    Ok(lock)
}

fn require_dedicated_empty_directory(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let known_file = name.to_str().is_some_and(|name| {
            matches!(
                name,
                ".DS_Store" | ".localized" | "desktop.ini" | "Thumbs.db" | "Icon\r"
            )
        });
        if known_file && file_type.is_file() {
            continue;
        }
        return Err(invalid(
            "choose an empty folder dedicated to shared Sonafolio notebooks",
        ));
    }
    Ok(())
}

fn reject_attached_work_path(root: &Path) -> io::Result<()> {
    if root.components().any(|component| {
        let name = component.as_os_str().to_string_lossy().to_lowercase();
        matches!(name.as_str(), "sessions" | "recording-staging")
    }) || path_entry_exists(&root.join("session.json"))?
        || path_entry_exists(&root.join("sessions"))?
        || path_entry_exists(&root.join("recording-staging"))?
    {
        return Err(invalid(
            "choose a dedicated shared folder, not a local work or sessions folder",
        ));
    }
    Ok(())
}

fn path_entry_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn resolved_path(path: &Path) -> io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut candidate = absolute.clone();
    let mut suffix = Vec::new();
    loop {
        match fs::canonicalize(&candidate) {
            Ok(mut resolved) => {
                for component in suffix.iter().rev() {
                    resolved.push(component);
                }
                return match fs::canonicalize(&resolved) {
                    Ok(canonical) => Ok(canonical),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(resolved),
                    Err(error) => Err(error),
                };
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let component = candidate
                    .file_name()
                    .ok_or_else(|| invalid("path has no existing ancestor"))?;
                suffix.push(component.to_os_string());
                candidate = candidate
                    .parent()
                    .ok_or_else(|| invalid("path has no existing ancestor"))?
                    .to_owned();
            }
            Err(error) => return Err(error),
        }
    }
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    path_prefix(left, right) || path_prefix(right, left)
}

fn path_prefix(parent: &Path, child: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut parent_components = parent.components();
        let mut child_components = child.components();
        loop {
            match (parent_components.next(), child_components.next()) {
                (None, _) => return true,
                (Some(left), Some(right))
                    if left.as_os_str().to_string_lossy().to_lowercase()
                        == right.as_os_str().to_string_lossy().to_lowercase() => {}
                _ => return false,
            }
        }
    }
    #[cfg(not(windows))]
    {
        child.starts_with(parent)
    }
}

fn validate_checkout_root(local_library: &Path, shared_root: &Path) -> io::Result<PathBuf> {
    let local_library = local_library.canonicalize()?;
    if !local_library.is_dir()
        || paths_overlap(&local_library, &shared_root.canonicalize()?)
        || path_entry_exists(&local_library.join("library-id"))?
        || path_entry_exists(&local_library.join("session.json"))?
        || local_library.file_name().is_some_and(|name| {
            matches!(
                name.to_string_lossy().to_lowercase().as_str(),
                "sessions" | "recording-staging"
            )
        })
    {
        return Err(invalid(
            "choose a local recording folder for the working copy",
        ));
    }
    Ok(local_library)
}

/// Move a complete staged session into its final local name without ever replacing a concurrent
/// or unrelated directory. Plain Unix `rename` can replace an empty destination directory, so use
/// the operating system's exclusive rename operation where available.
fn rename_directory_noclobber(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::{
            ffi::CString,
            os::raw::{c_char, c_int, c_uint},
            os::unix::ffi::OsStrExt,
        };

        unsafe extern "C" {
            fn renameat2(
                olddirfd: c_int,
                oldpath: *const c_char,
                newdirfd: c_int,
                newpath: *const c_char,
                flags: c_uint,
            ) -> c_int;
        }

        let source = CString::new(source.as_os_str().as_bytes())
            .map_err(|_| invalid("invalid staged notebook path"))?;
        let destination = CString::new(destination.as_os_str().as_bytes())
            .map_err(|_| invalid("invalid local notebook path"))?;
        // Linux AT_FDCWD and RENAME_NOREPLACE.
        let result = unsafe { renameat2(-100, source.as_ptr(), -100, destination.as_ptr(), 1) };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::{
            ffi::CString,
            os::raw::{c_char, c_int, c_uint},
            os::unix::ffi::OsStrExt,
        };

        unsafe extern "C" {
            fn renameatx_np(
                olddirfd: c_int,
                oldpath: *const c_char,
                newdirfd: c_int,
                newpath: *const c_char,
                flags: c_uint,
            ) -> c_int;
        }

        let source = CString::new(source.as_os_str().as_bytes())
            .map_err(|_| invalid("invalid staged notebook path"))?;
        let destination = CString::new(destination.as_os_str().as_bytes())
            .map_err(|_| invalid("invalid local notebook path"))?;
        // Darwin AT_FDCWD and RENAME_EXCL.
        let result =
            unsafe { renameatx_np(-2, source.as_ptr(), -2, destination.as_ptr(), 0x0000_0004) };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileW(existing: *const u16, new: *const u16) -> i32;
        }

        let wide_path = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<_>>()
        };
        let existing = wide_path(source);
        let new = wide_path(destination);
        // Both paths come from a canonical local library, and the final filename is validated.
        // MoveFileW requires a vacant destination, including when a directory there is empty.
        if unsafe { MoveFileW(existing.as_ptr(), new.as_ptr()) } != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::AlreadyExists || fs::symlink_metadata(destination).is_ok()
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "A local copy already exists in that library.",
            ));
        }
        Err(error)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        if fs::symlink_metadata(destination).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "A local copy already exists in that library.",
            ));
        }
        fs::rename(source, destination)
    }
}
fn safe_relative(path: &str) -> bool {
    if path.is_empty() || path.contains('\\') || path.starts_with('/') {
        return false;
    }
    path.split('/').all(|part| {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with(['.', ' '])
            || part.chars().any(|c| c < ' ' || "<>:\"|?*".contains(c))
        {
            return false;
        }
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
            return false;
        }
        if stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9')
        {
            return false;
        }
        true
    })
}
fn allowed_path(name: &str) -> bool {
    let first = name.split('/').next().unwrap_or("");
    let allowed = matches!(
        first,
        "session.json"
            | "meta.json"
            | "transcript.jsonl"
            | "edits.json"
            | "speakers.json"
            | "manifest.json"
            | "transcript.md"
            | "transcript.txt"
            | "session.txt"
            | "session.md"
            | "summary.md"
            | "local.flac"
            | "remote.flac"
            | "local.wav"
            | "remote.wav"
            | "matter.json"
            | "assistant"
            | "notebook"
            | "versions"
            | "source"
    );
    allowed
        && !name.split('/').any(|part| {
            part.eq_ignore_ascii_case("embeddings.json")
                || part.to_ascii_lowercase().ends_with(".tmp")
        })
}
fn validate_paths<'a>(paths: impl Iterator<Item = &'a String>) -> io::Result<()> {
    let mut folded = std::collections::HashSet::new();
    for path in paths {
        if !safe_relative(path) || !allowed_path(path) || !folded.insert(path.to_lowercase()) {
            return Err(invalid("unsafe, disallowed, or colliding path"));
        }
    }
    Ok(())
}
fn digest(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}
fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Library {
    /// Open a folder explicitly selected by the user. The caller persists the library ID.
    pub fn new(root: impl Into<PathBuf>, library_id: Uuid) -> Self {
        Self {
            root: root.into(),
            library_id,
        }
    }

    pub fn open(root: &Path) -> io::Result<Self> {
        let marker_path = root.join("library-id");
        let metadata = fs::symlink_metadata(&marker_path)?;
        if !metadata.file_type().is_file() || metadata.len() > 1024 {
            return Err(invalid("shared library marker must be a regular file"));
        }
        let mut marker = String::new();
        File::open(marker_path)?
            .take(1024)
            .read_to_string(&mut marker)?;
        let library_id = Uuid::parse_str(marker.trim()).map_err(io::Error::other)?;
        Ok(Self::new(root, library_id))
    }

    /// Reopen a remembered shared folder only if its on-disk identity still matches the saved
    /// identity. Call this at each use rather than trusting a cached path/ID pair.
    pub fn open_expected(root: &Path, library_id: Uuid) -> io::Result<Self> {
        let canonical_root = fs::canonicalize(root)?;
        reject_attached_work_path(&canonical_root)?;
        let library = Self::open(&canonical_root)?;
        if library.library_id != library_id {
            return Err(invalid("the shared library identity has changed"));
        }
        Ok(library)
    }

    /// Return a confined destination for one reviewed HTML revision.
    pub fn reviewed_minutes_destination(&self, revision: Uuid) -> io::Result<PathBuf> {
        let root = self.root.canonicalize()?;
        let directory = root.join("reviewed-minutes");
        match fs::create_dir(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let metadata = fs::symlink_metadata(&directory)?;
        if !metadata.file_type().is_dir() || directory.canonicalize()?.parent() != Some(&root) {
            return Err(invalid(
                "The reviewed minutes folder must be inside the connected library.",
            ));
        }
        Ok(directory.join(format!("{revision}.html")))
    }

    /// Attach plain-text feedback to the exact immutable revision. Feedback is local to this
    /// shared folder; Sonafolio does not run an upload or sync operation for this write.
    pub fn add_revision_feedback(
        &self,
        item: Uuid,
        revision: Uuid,
        text: &str,
    ) -> io::Result<RevisionFeedback> {
        let text = text.trim();
        if text.is_empty() || text.len() > MAX_FEEDBACK_BYTES || text.contains('\0') {
            return Err(invalid(
                "feedback must contain 1 to 16384 bytes of plain text",
            ));
        }
        self.read_revision(item, revision)?;
        let directory = self.feedback_revision_directory(revision, true)?;
        let feedback = RevisionFeedback {
            id: Uuid::new_v4(),
            revision_id: revision,
            created_at_unix_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_millis()
                .try_into()
                .unwrap_or(u64::MAX),
            text: text.to_owned(),
        };
        let path = directory.join(format!("{}.json", feedback.id));
        let mut staged = tempfile::NamedTempFile::new_in(&directory)?;
        serde_json::to_writer(&mut staged, &feedback).map_err(io::Error::other)?;
        staged.as_file().sync_all()?;
        staged
            .persist_noclobber(path)
            .map_err(|error| error.error)?;
        Ok(feedback)
    }

    /// Read only feedback stored under this immutable revision. Malformed entries fail closed.
    pub fn revision_feedback(&self, revision: Uuid) -> io::Result<Vec<RevisionFeedback>> {
        let directory = match self.feedback_revision_directory(revision, false) {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut feedback = Vec::new();
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            if feedback.len() >= 512 {
                return Err(invalid("too many feedback entries on this revision"));
            }
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.file_type().is_file() || metadata.len() > MAX_FEEDBACK_JSON_BYTES as u64 {
                return Err(invalid("feedback entry is not a bounded regular file"));
            }
            let file = File::open(&path)?;
            let mut bytes = Vec::new();
            file.take((MAX_FEEDBACK_JSON_BYTES + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() > MAX_FEEDBACK_JSON_BYTES {
                return Err(invalid("feedback entry exceeded its size limit"));
            }
            let item: RevisionFeedback =
                serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            if item.revision_id != revision
                || item.text.trim().is_empty()
                || item.text.len() > MAX_FEEDBACK_BYTES
                || item.text.contains('\0')
                || entry.file_name() != std::ffi::OsStr::new(&format!("{}.json", item.id))
            {
                return Err(invalid(
                    "feedback entry does not match its revision or filename",
                ));
            }
            feedback.push(item);
        }
        feedback.sort_by_key(|item| (item.created_at_unix_ms, item.id));
        Ok(feedback)
    }

    fn feedback_revision_directory(&self, revision: Uuid, create: bool) -> io::Result<PathBuf> {
        let root = self.root.canonicalize()?;
        let base = root.join("review-feedback");
        if create {
            match fs::create_dir(&base) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        let metadata = fs::symlink_metadata(&base)?;
        if !metadata.file_type().is_dir() || base.canonicalize()?.parent() != Some(&root) {
            return Err(invalid(
                "feedback folder must be inside the connected library",
            ));
        }
        let directory = base.join(revision.to_string());
        if create {
            match fs::create_dir(&directory) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        let metadata = fs::symlink_metadata(&directory)?;
        if !metadata.file_type().is_dir()
            || directory.canonicalize()?.parent() != Some(&base.canonicalize()?)
        {
            return Err(invalid(
                "revision feedback folder must be confined to the shared library",
            ));
        }
        Ok(directory)
    }

    /// Connect a user-selected sync folder. A new marker is created only in a dedicated empty
    /// directory, and concurrent Sonafolio processes adopt the same atomically-published ID.
    pub fn connect(root: &Path, local_library: Option<&Path>) -> io::Result<Self> {
        let selected_path = resolved_path(root)?;
        reject_attached_work_path(&selected_path)?;
        if let Some(local) = local_library {
            let local_path = resolved_path(local)?;
            if paths_overlap(&selected_path, &local_path) {
                return Err(invalid(
                    "the shared folder must be separate from the local recording library",
                ));
            }
        }

        fs::create_dir_all(root)?;
        let root = fs::canonicalize(root)?;
        reject_attached_work_path(&root)?;
        let _connect_lock = connect_lock(&root)?;

        let marker = root.join("library-id");
        match fs::symlink_metadata(&marker) {
            Ok(_) => return Self::open(&root),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        require_dedicated_empty_directory(&root)?;

        match publish_marker(&root) {
            Ok(library) => Ok(library),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Self::open(&root),
            Err(error) => Err(error),
        }
    }

    pub fn initialize(root: &Path) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        let root = fs::canonicalize(root)?;
        let _connect_lock = connect_lock(&root)?;
        publish_marker(&root)
    }

    /// Publish the local notebook against the revision this copy came from.
    pub fn publish_notebook(&self, source: &Path) -> io::Result<Revision> {
        let source_root = source.canonicalize()?;
        let source = source_root.as_path();
        let _session = sonafolio_notebook::lock_session(source)?;
        notebook_id(source)?;
        if self
            .root
            .canonicalize()?
            .starts_with(source.canonicalize()?)
        {
            return Err(invalid(
                "Choose a shared folder outside the local notebook.",
            ));
        }
        let state = self.local_state_path(source);
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(state.with_extension("lock"))?;
        lock.lock()?;
        let mut copy: SharedCopy = match File::open(&state) {
            Ok(file) => serde_json::from_reader(file).map_err(io::Error::other)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let copy = SharedCopy {
                    item_id: Uuid::new_v4(),
                    parent: None,
                    pending: None,
                };
                save_copy(&state, &copy)?;
                copy
            }
            Err(error) => return Err(error),
        };
        let mut replayed = None;
        if let Some(pending) = &copy.pending {
            match self.read_revision(copy.item_id, pending.revision_id) {
                Ok(revision) => {
                    if revision.parents != pending.parent.into_iter().collect::<Vec<_>>()
                        || revision.files != pending.files
                    {
                        return Err(invalid(
                            "The published revision does not match the pending publication.",
                        ));
                    }
                    copy.parent = Some(revision.revision_id);
                    copy.pending = None;
                    save_copy(&state, &copy)?;
                    replayed = Some(revision);
                }
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && !self
                            .revisions(copy.item_id)
                            .join(format!("{}.json", pending.revision_id))
                            .exists() => {}
                Err(error) => return Err(error),
            }
        }
        let mut revision = self.stage_revision(copy.item_id, copy.parent, source)?;
        if let Some(replayed) = replayed
            && replayed.files == revision.files
        {
            return Ok(replayed);
        }
        if let Some(pending) = &copy.pending
            && pending.parent == copy.parent
            && pending.files == revision.files
        {
            revision.revision_id = pending.revision_id;
        }
        copy.pending = Some(PendingRevision {
            revision_id: revision.revision_id,
            parent: copy.parent,
            files: revision.files.clone(),
        });
        save_copy(&state, &copy)?;
        self.write_manifest(&revision)?;
        copy.parent = Some(revision.revision_id);
        copy.pending = None;
        save_copy(&state, &copy)?;
        Ok(revision)
    }

    /// Download a verified branch to the local session folder and remember its parent.
    pub fn checkout_notebook(
        &self,
        item_id: Uuid,
        revision_id: Uuid,
        local_library: &Path,
    ) -> io::Result<PathBuf> {
        let local_library = local_library.canonicalize()?;
        if paths_overlap(&local_library, &self.root.canonicalize()?)
            || local_library.join("library-id").exists()
        {
            return Err(invalid(
                "Choose a local recording folder for the working copy.",
            ));
        }
        let sessions = local_library.join("sessions");
        fs::create_dir_all(&sessions)?;
        let stage = tempfile::Builder::new()
            .prefix(".sonafolio-copy-")
            .tempdir_in(&sessions)?;
        let copy = stage.path().join("notebook");
        self.materialize(item_id, revision_id, &copy)?;
        let destination = sessions.join(notebook_id(&copy)?);
        save_copy(
            &self.local_state_path(&copy),
            &SharedCopy {
                item_id,
                parent: Some(revision_id),
                pending: None,
            },
        )?;
        rename_directory_noclobber(&copy, &destination)?;
        Ok(destination)
    }

    /// Reopen a legitimate existing local copy before attempting a remote checkout. Its transcript
    /// and edits remain untouched when another device has advanced the selected shared revision.
    /// If there is no matching copy, this performs the same verified, no-clobber checkout as
    /// `checkout_notebook`.
    pub fn open_or_checkout_notebook(
        &self,
        item_id: Uuid,
        revision_id: Uuid,
        local_library: &Path,
    ) -> io::Result<WorkingCopy> {
        let local_root = validate_checkout_root(local_library, &self.root)?;
        if let Some(copy) = self.find_existing_working_copy(item_id, &local_root)? {
            return Ok(copy);
        }
        let path = match self.checkout_notebook(item_id, revision_id, &local_root) {
            Ok(path) => path,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return self
                    .find_existing_working_copy(item_id, &local_root)?
                    .ok_or(error);
            }
            Err(error) => return Err(error),
        };
        Ok(WorkingCopy {
            path,
            parent: revision_id,
            existing: false,
        })
    }

    fn find_existing_working_copy(
        &self,
        item_id: Uuid,
        local_root: &Path,
    ) -> io::Result<Option<WorkingCopy>> {
        let sessions = local_root.join("sessions");
        match fs::symlink_metadata(&sessions) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => {
                return Err(invalid(
                    "the local sessions directory is not a real directory",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let sessions = fs::canonicalize(sessions)?;
        if !sessions.starts_with(local_root) {
            return Err(invalid(
                "the local sessions directory escapes the recording library",
            ));
        }

        let mut matching = None;
        for entry in fs::read_dir(&sessions)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if !file_type.is_dir() {
                continue;
            }
            let path = entry.path();
            let state_path = path.join(format!(".sonafolio-shared-{}.json", self.library_id));
            let state_metadata = match fs::symlink_metadata(&state_path) {
                Ok(metadata) if metadata.file_type().is_file() => metadata,
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if state_metadata.len() > 1024 * 1024 {
                continue;
            }
            let copy: SharedCopy = match File::open(&state_path)
                .map(|file| file.take(1024 * 1024 + 1))
                .and_then(|file| serde_json::from_reader(file).map_err(io::Error::other))
            {
                Ok(copy) => copy,
                Err(_) => continue,
            };
            if copy.item_id != item_id {
                continue;
            }
            let Some(parent) = copy.parent else {
                continue;
            };
            let session_id = match notebook_id(&path) {
                Ok(session_id) => session_id,
                Err(_) => continue,
            };
            let directory_name = entry.file_name();
            if directory_name.to_str() != Some(session_id.as_str()) {
                continue;
            }
            let canonical_copy = fs::canonicalize(&path)?;
            if canonical_copy.parent() != Some(sessions.as_path()) {
                return Err(invalid(
                    "the local working copy escapes its sessions directory",
                ));
            }
            if matching.is_some() {
                return Err(invalid(
                    "more than one local working copy matches this shared notebook",
                ));
            }
            matching = Some(WorkingCopy {
                path: canonical_copy,
                parent,
                existing: true,
            });
        }
        Ok(matching)
    }

    fn local_state_path(&self, source: &Path) -> PathBuf {
        source.join(format!(".sonafolio-shared-{}.json", self.library_id))
    }

    /// Discover branches without reading audio. Objects are verified when a branch is opened.
    pub fn session_revisions(&self) -> io::Result<Vec<SessionRevision>> {
        Ok(self.session_catalog()?.revisions)
    }

    /// Keep a partially synchronized notebook from hiding other readable notebooks.
    pub fn session_catalog(&self) -> io::Result<SessionCatalog> {
        let mut catalog = SessionCatalog::default();
        let entries = match fs::read_dir(self.root.join("revisions")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(catalog),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let Ok(entry) = entry else {
                catalog.pending_items += 1;
                continue;
            };
            let Some(item) = entry
                .file_name()
                .to_str()
                .and_then(|name| Uuid::parse_str(name).ok())
            else {
                continue;
            };
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => {}
                Ok(_) => continue,
                Err(_) => {
                    catalog.pending_items += 1;
                    continue;
                }
            }
            let Ok(heads) = self.branch_tips(item) else {
                catalog.pending_items += 1;
                continue;
            };
            let has_conflict = heads.len() > 1;
            catalog.revisions.extend(
                heads
                    .into_iter()
                    .filter(|rev| rev.files.contains_key("session.json"))
                    .map(|rev| {
                        let title = self.session_title(&rev).unwrap_or_else(|| {
                            format!("Notebook {}", &rev.item_id.to_string()[..8])
                        });
                        SessionRevision {
                            item_id: item,
                            revision_id: rev.revision_id,
                            title,
                            has_conflict,
                        }
                    }),
            );
        }
        catalog.revisions.sort_by(|a, b| {
            (&a.title, a.item_id, a.revision_id).cmp(&(&b.title, b.item_id, b.revision_id))
        });
        Ok(catalog)
    }

    fn session_title(&self, revision: &Revision) -> Option<String> {
        let hash = revision.files.get("meta.json")?;
        let mut bytes = Vec::new();
        File::open(self.object(hash))
            .ok()?
            .take(1024 * 1024)
            .read_to_end(&mut bytes)
            .ok()?;
        if hex::encode(Sha256::digest(&bytes)) != *hash {
            return None;
        }
        let meta: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        meta["title"]
            .as_str()
            .filter(|title| !title.trim().is_empty())
            .map(str::to_owned)
    }
    fn revisions(&self, item: Uuid) -> PathBuf {
        self.root.join("revisions").join(item.to_string())
    }
    fn object(&self, hash: &str) -> PathBuf {
        self.root.join("objects").join(hash)
    }

    /// Publish only a stable, completed local snapshot. All files are rechecked while copying.
    pub fn publish(
        &self,
        item_id: Uuid,
        parent: Option<Uuid>,
        source: &Path,
    ) -> io::Result<Revision> {
        let source = source.canonicalize()?;
        let _session = source
            .join("session.json")
            .is_file()
            .then(|| sonafolio_notebook::lock_session(&source))
            .transpose()?;
        let revision = self.stage_revision(item_id, parent, &source)?;
        self.write_manifest(&revision)?;
        Ok(revision)
    }

    fn stage_revision(
        &self,
        item_id: Uuid,
        parent: Option<Uuid>,
        source: &Path,
    ) -> io::Result<Revision> {
        if !source.is_dir() {
            return Err(invalid("snapshot source must be a directory"));
        }
        if let Some(id) = parent {
            self.read_revision(item_id, id)?;
        }
        fs::create_dir_all(self.root.join("objects"))?;
        let mut files = BTreeMap::new();
        for entry in WalkDir::new(source).follow_links(false) {
            let entry = entry.map_err(io::Error::other)?;
            if entry.file_type().is_symlink() {
                return Err(invalid("symbolic links are not supported"));
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(source)
                .map_err(io::Error::other)?;
            let name = relative
                .to_str()
                .ok_or_else(|| invalid("non-UTF-8 path"))?
                .replace(std::path::MAIN_SEPARATOR, "/");
            if !safe_relative(&name) {
                return Err(invalid("invalid snapshot path"));
            }
            if !allowed_path(&name) {
                continue;
            }
            let hash = digest(entry.path())?;
            let object = self.object(&hash);
            if !object.exists() {
                let temp = self
                    .root
                    .join("objects")
                    .join(format!(".{}.tmp", Uuid::new_v4()));
                let copied = (|| {
                    let mut staged = OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(&temp)?;
                    io::copy(&mut File::open(entry.path())?, &mut staged)?;
                    staged.sync_all()?;
                    drop(staged);
                    if digest(&temp)? != hash {
                        return Err(invalid("source changed while copying"));
                    }
                    match fs::rename(&temp, &object) {
                        Ok(()) => {}
                        Err(e) if object.exists() && digest(&object)? == hash => {
                            let _ = e;
                        }
                        Err(e) => return Err(e),
                    };
                    Ok(())
                })();
                let _ = fs::remove_file(temp);
                copied?;
            }
            if digest(&object)? != hash {
                return Err(invalid("shared object hash mismatch"));
            }
            files.insert(name, hash);
        }
        validate_paths(files.keys())?;
        if files.contains_key("session.json") {
            self.verify_snapshot_seals(&files)?;
        }
        Ok(Revision {
            schema_version: 1,
            library_id: self.library_id,
            item_id,
            revision_id: Uuid::new_v4(),
            parents: parent.into_iter().collect(),
            files,
        })
    }

    fn verify_snapshot_seals(&self, files: &BTreeMap<String, String>) -> io::Result<()> {
        let descriptor: serde_json::Value =
            serde_json::from_reader(File::open(self.object(&files["session.json"]))?)
                .map_err(io::Error::other)?;
        let session_id = descriptor["id"]
            .as_str()
            .ok_or_else(|| invalid("Invalid notebook identifier."))?;
        for (name, hash) in files {
            if name != "manifest.json"
                && !(name.starts_with("versions/") && name.ends_with("/manifest.json"))
            {
                continue;
            }
            let manifest: serde_json::Value =
                serde_json::from_reader(File::open(self.object(hash))?)
                    .map_err(io::Error::other)?;
            let version = if name == "manifest.json" {
                "v1"
            } else {
                name.strip_prefix("versions/")
                    .and_then(|path| path.strip_suffix("/manifest.json"))
                    .filter(|version| !version.contains('/'))
                    .ok_or_else(|| invalid("Invalid version seal path."))?
            };
            if manifest["schemaVersion"] != 1
                || manifest["sessionId"] != session_id
                || manifest["versionId"] != version
            {
                return Err(invalid("Invalid notebook seal identity."));
            }
            let entries = manifest["files"]
                .as_array()
                .ok_or_else(|| invalid("Invalid notebook seal."))?;
            for entry in entries {
                let name = entry["name"]
                    .as_str()
                    .ok_or_else(|| invalid("Invalid notebook seal path."))?;
                if name
                    .rsplit('/')
                    .next()
                    .is_some_and(|component| component.eq_ignore_ascii_case("embeddings.json"))
                {
                    continue;
                }
                let object = files
                    .get(name)
                    .filter(|hash| {
                        entry["sha256"]
                            .as_str()
                            .is_some_and(|expected| hash.eq_ignore_ascii_case(expected))
                    })
                    .ok_or_else(|| {
                        invalid("The shared snapshot does not match its notebook seal.")
                    })?;
                if Some(self.object(object).metadata()?.len()) != entry["sizeBytes"].as_u64() {
                    return Err(invalid(
                        "The shared snapshot does not match its notebook seal.",
                    ));
                }
            }
        }
        Ok(())
    }

    fn write_manifest(&self, revision: &Revision) -> io::Result<()> {
        let dir = self.revisions(revision.item_id);
        fs::create_dir_all(&dir)?;
        let mut temporary = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(&mut temporary, revision).map_err(io::Error::other)?;
        temporary.flush()?;
        temporary.as_file().sync_all()?;
        let destination = dir.join(format!("{}.json", revision.revision_id));
        if path_entry_exists(&destination)? {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        // The per-copy ancestry lease serializes retries of this UUID. Use
        // rename because some supported shared folders do not support links.
        temporary
            .persist(destination)
            .map_err(|error| error.error)?;
        Ok(())
    }

    fn read_manifest(&self, item: Uuid, id: Uuid) -> io::Result<Revision> {
        let file = File::open(self.revisions(item).join(format!("{id}.json")))?;
        let rev: Revision = serde_json::from_reader(file).map_err(io::Error::other)?;
        if rev.schema_version != 1
            || rev.library_id != self.library_id
            || rev.item_id != item
            || rev.revision_id != id
            || rev.parents.contains(&id)
        {
            return Err(invalid("invalid revision identity"));
        }
        validate_paths(rev.files.keys())?;
        if !rev.files.values().all(|hash| valid_hash(hash)) {
            return Err(invalid("invalid revision object hash"));
        }
        Ok(rev)
    }

    /// Validate the complete revision and all referenced objects before returning it.
    pub fn read_revision(&self, item: Uuid, id: Uuid) -> io::Result<Revision> {
        let revision = self.read_manifest(item, id)?;
        self.verify_objects(&revision)?;
        Ok(revision)
    }

    fn verify_objects(&self, revision: &Revision) -> io::Result<()> {
        for hash in revision.files.values() {
            if digest(&self.object(hash))? != *hash {
                return Err(invalid("invalid revision object"));
            }
        }
        Ok(())
    }

    fn branch_tips(&self, item: Uuid) -> io::Result<Vec<Revision>> {
        let mut revisions = Vec::new();
        let dir = self.revisions(item);
        if !dir.exists() {
            return Ok(revisions);
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(id) = name
                .strip_suffix(".json")
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            revisions.push(self.read_manifest(item, id)?);
        }
        let parents: std::collections::HashSet<_> = revisions
            .iter()
            .flat_map(|r| r.parents.iter().copied())
            .collect();
        revisions.retain(|r| !parents.contains(&r.revision_id));
        Ok(revisions)
    }

    /// Return all verified branch tips. Multiple tips require explicit conflict resolution.
    pub fn heads(&self, item: Uuid) -> io::Result<Vec<Revision>> {
        let revisions = self.branch_tips(item)?;
        for revision in &revisions {
            self.verify_objects(revision)?;
        }
        Ok(revisions)
    }

    /// Make a reviewed branch current by appending a revision that links to every reviewed tip.
    pub fn resolve(
        &self,
        item: Uuid,
        chosen: Uuid,
        expected_tips: &[Uuid],
    ) -> io::Result<Revision> {
        let tips = self.branch_tips(item)?;
        let mut current = tips.iter().map(|r| r.revision_id).collect::<Vec<_>>();
        let mut expected = expected_tips.to_vec();
        current.sort_unstable();
        expected.sort_unstable();
        if current.len() < 2 || current != expected {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Review the latest shared revisions before choosing a version.",
            ));
        }
        let selected = tips
            .iter()
            .find(|r| r.revision_id == chosen)
            .ok_or_else(|| invalid("chosen revision is not a current branch"))?;
        for tip in &tips {
            self.verify_objects(tip)?;
        }
        let revision = Revision {
            revision_id: Uuid::new_v4(),
            parents: current,
            ..selected.clone()
        };
        self.write_manifest(&revision)?;
        Ok(revision)
    }

    /// Materialize into an empty destination. The caller decides when to switch its local copy.
    pub fn materialize(&self, item: Uuid, id: Uuid, destination: &Path) -> io::Result<()> {
        let revision = self.read_revision(item, id)?;
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let stage = parent.join(format!(".sonafolio-{}.tmp", Uuid::new_v4()));
        fs::create_dir(&stage)?;
        let result = (|| {
            for (path, hash) in revision.files {
                let target = stage.join(path);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(self.object(&hash), &target)?;
                if digest(&target)? != hash {
                    return Err(invalid("copied object hash mismatch"));
                }
            }
            if fs::symlink_metadata(destination).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination exists",
                ));
            }
            fs::rename(&stage, destination)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&stage);
        }
        result?;
        Ok(())
    }
}

fn notebook_id(path: &Path) -> io::Result<String> {
    let session_path = path.join("session.json");
    let metadata = fs::symlink_metadata(&session_path)?;
    if !metadata.file_type().is_file() || metadata.len() > 1024 * 1024 {
        return Err(invalid(
            "the notebook session descriptor is not a regular file",
        ));
    }
    let session: serde_json::Value =
        serde_json::from_reader(File::open(session_path)?.take(1024 * 1024 + 1))
            .map_err(io::Error::other)?;
    if session["endedAtUtc"].as_str().is_none_or(str::is_empty) {
        return Err(invalid("Only completed notebooks can be shared."));
    }
    let id = session["id"]
        .as_str()
        .filter(|id| safe_relative(id) && !id.contains('/'))
        .ok_or_else(|| invalid("The notebook has an invalid session identifier."))?;
    Ok(id.into())
}

fn save_copy(path: &Path, copy: &SharedCopy) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("The local notebook folder is missing."))?;
    let mut pending = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut pending, copy).map_err(io::Error::other)?;
    pending.as_file().sync_all()?;
    pending.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_session(path: &Path, id: &str, text: &str) {
        fs::create_dir_all(path).unwrap();
        fs::write(
            path.join("session.json"),
            format!(r#"{{"id":"{id}","endedAtUtc":"2026-12-01T10:00:00Z"}}"#),
        )
        .unwrap();
        fs::write(path.join("transcript.txt"), text).unwrap();
    }

    #[test]
    fn reviewed_minutes_destination_is_distinct_from_full_notebooks() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let library = Library::initialize(root).unwrap();
        let revision = Uuid::new_v4();
        let path = library.reviewed_minutes_destination(revision).unwrap();
        assert_eq!(
            path,
            root.canonicalize()
                .unwrap()
                .join("reviewed-minutes")
                .join(format!("{revision}.html"))
        );
        assert!(!path.exists());
        fs::remove_dir(path.parent().unwrap()).unwrap();
        fs::write(path.parent().unwrap(), b"Unexpected file").unwrap();
        assert!(library.reviewed_minutes_destination(revision).is_err());
    }

    #[test]
    fn revision_feedback_is_scoped_to_exact_revision() {
        let temp = tempfile::tempdir().unwrap();
        let library = Library::initialize(temp.path()).unwrap();
        let item = Uuid::new_v4();
        let source_root = tempfile::tempdir().unwrap();
        write_session(source_root.path(), "meeting", "first");
        let first = library
            .publish(item, None, source_root.path())
            .unwrap()
            .revision_id;
        write_session(source_root.path(), "meeting", "second");
        let second = library
            .publish(item, Some(first), source_root.path())
            .unwrap()
            .revision_id;
        let text = format!("Please check this paragraph.\n{}", "\t".repeat(12_000)) + "End";
        let saved = library.add_revision_feedback(item, first, &text).unwrap();
        assert_eq!(saved.text, text);
        assert!(
            library
                .add_revision_feedback(item, Uuid::new_v4(), "Missing")
                .is_err()
        );
        assert_eq!(saved.revision_id, first);
        assert_eq!(library.revision_feedback(first).unwrap(), vec![saved]);
        assert!(library.revision_feedback(second).unwrap().is_empty());
    }

    #[test]
    fn malformed_revision_feedback_fails_closed() {
        let temp = tempfile::tempdir().unwrap();
        let library = Library::initialize(temp.path()).unwrap();
        let revision = Uuid::new_v4();
        let directory = library.feedback_revision_directory(revision, true).unwrap();
        fs::write(
            directory.join(format!("{}.json", Uuid::new_v4())),
            b"not-json",
        )
        .unwrap();
        assert_eq!(
            library.revision_feedback(revision).unwrap_err().kind(),
            io::ErrorKind::Other
        );
        assert!(
            library
                .add_revision_feedback(Uuid::new_v4(), revision, " \n ")
                .is_err()
        );
        assert!(
            library
                .add_revision_feedback(
                    Uuid::new_v4(),
                    revision,
                    &"x".repeat(MAX_FEEDBACK_BYTES + 1)
                )
                .is_err()
        );
    }

    #[test]
    fn connect_initializes_atomically_and_concurrent_callers_adopt_one_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("drive/shared");
        let ids = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..12)
                .map(|_| scope.spawn(|| Library::connect(&root, None).unwrap().library_id))
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert!(ids.iter().all(|id| *id == ids[0]));
        let opened = Library::open_expected(&root, ids[0]).unwrap();
        assert_eq!(opened.library_id, ids[0]);
        assert!(Library::open_expected(&root, Uuid::new_v4()).is_err());
        assert_eq!(
            Library::initialize(&root).err().unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );
        fs::create_dir(root.join("sessions")).unwrap();
        assert!(Library::open_expected(&root, ids[0]).is_err());
    }

    #[test]
    fn connect_requires_a_dedicated_folder_and_rejects_both_local_overlap_directions() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("drive/shared");
        let future_local = shared.join("future-local-library");
        assert!(Library::connect(&shared, Some(&future_local)).is_err());
        assert!(!shared.exists());

        let shared = tmp.path().join("drive/shared");
        let local_parent = tmp.path().join("drive");
        assert!(Library::connect(&shared, Some(&local_parent)).is_err());
        assert!(!shared.exists());

        let occupied = tmp.path().join("occupied");
        fs::create_dir(&occupied).unwrap();
        fs::write(occupied.join("notes.txt"), "keep").unwrap();
        assert!(Library::connect(&occupied, None).is_err());
        assert!(!occupied.join("library-id").exists());
        assert_eq!(
            fs::read_to_string(occupied.join("notes.txt")).unwrap(),
            "keep"
        );

        let sessions = tmp.path().join("recordings/sessions");
        assert!(Library::connect(&sessions, None).is_err());
        assert!(!sessions.exists());

        let sidecars = tmp.path().join("sidecars");
        fs::create_dir(&sidecars).unwrap();
        fs::write(sidecars.join(".DS_Store"), "finder").unwrap();
        fs::write(sidecars.join("desktop.ini"), "explorer").unwrap();
        assert!(Library::connect(&sidecars, None).is_ok());
    }

    #[test]
    fn separate_working_copies_keep_edits_when_head_advances_and_sync_objects_are_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = Library::connect(&tmp.path().join("shared"), None).unwrap();
        let origin = tmp.path().join("original/sessions/meeting");
        write_session(&origin, "meeting", "Initial");
        let first = shared.publish_notebook(&origin).unwrap();

        let desktop = tmp.path().join("desktop-library");
        let laptop = tmp.path().join("laptop-library");
        fs::create_dir(&desktop).unwrap();
        fs::create_dir(&laptop).unwrap();
        let desktop_copy = shared
            .open_or_checkout_notebook(first.item_id, first.revision_id, &desktop)
            .unwrap();
        let laptop_copy = shared
            .open_or_checkout_notebook(first.item_id, first.revision_id, &laptop)
            .unwrap();
        assert!(!desktop_copy.existing && !laptop_copy.existing);
        assert_ne!(desktop_copy.path, laptop_copy.path);

        fs::write(desktop_copy.path.join("transcript.txt"), "Desktop edits").unwrap();
        fs::write(laptop_copy.path.join("transcript.txt"), "Laptop edits").unwrap();
        let advanced = shared.publish_notebook(&desktop_copy.path).unwrap();
        assert_eq!(advanced.parents, vec![first.revision_id]);

        let unrelated = tmp.path().join("unrelated-library");
        let unrelated_session = unrelated.join("sessions/meeting");
        write_session(&unrelated_session, "meeting", "Unrelated and must remain");
        assert_eq!(
            shared
                .open_or_checkout_notebook(first.item_id, advanced.revision_id, &unrelated)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            fs::read_to_string(unrelated_session.join("transcript.txt")).unwrap(),
            "Unrelated and must remain"
        );

        let empty_collision = tmp.path().join("empty-collision");
        let empty_destination = empty_collision.join("sessions/meeting");
        fs::create_dir_all(&empty_destination).unwrap();
        assert_eq!(
            shared
                .open_or_checkout_notebook(first.item_id, advanced.revision_id, &empty_collision)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(empty_destination.is_dir());
        assert_eq!(fs::read_dir(&empty_destination).unwrap().count(), 0);

        // Simulate Drive exposing the newer manifest before every object has arrived. A valid
        // local working copy is still reopened without reading or refreshing those objects.
        fs::remove_file(shared.object(&advanced.files["transcript.txt"])).unwrap();
        let reopened = shared
            .open_or_checkout_notebook(first.item_id, advanced.revision_id, &laptop)
            .unwrap();
        assert!(reopened.existing);
        assert_eq!(reopened.parent, first.revision_id);
        assert_eq!(reopened.path, laptop_copy.path);
        assert_eq!(
            fs::read_to_string(reopened.path.join("transcript.txt")).unwrap(),
            "Laptop edits"
        );
    }

    #[test]
    fn concurrent_checkouts_publish_at_most_one_copy_without_replacing_it() {
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::connect(&tmp.path().join("shared"), None).unwrap();
        let source = tmp.path().join("source/meeting");
        write_session(&source, "meeting", "shared snapshot");
        let revision = library.publish_notebook(&source).unwrap();
        let local = tmp.path().join("local-library");
        fs::create_dir(&local).unwrap();

        let results = std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                library.open_or_checkout_notebook(revision.item_id, revision.revision_id, &local)
            });
            let second = scope.spawn(|| {
                library.open_or_checkout_notebook(revision.item_id, revision.revision_id, &local)
            });
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert!(results.iter().any(Result::is_ok));
        assert!(results.iter().all(|result| {
            result.is_ok() || result.as_ref().unwrap_err().kind() == io::ErrorKind::AlreadyExists
        }));
        let copy = local.join("sessions/meeting");
        assert_eq!(notebook_id(&copy).unwrap(), "meeting");
        assert_eq!(
            fs::read_to_string(copy.join("transcript.txt")).unwrap(),
            "shared snapshot"
        );
        let marker: SharedCopy =
            serde_json::from_reader(File::open(library.local_state_path(&copy)).unwrap()).unwrap();
        assert_eq!(marker.item_id, revision.item_id);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_local_session_is_not_adopted_as_a_working_copy() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let library = Library::connect(&tmp.path().join("shared"), None).unwrap();
        let origin = tmp.path().join("origin/meeting");
        write_session(&origin, "meeting", "source");
        let revision = library.publish(Uuid::new_v4(), None, &origin).unwrap();
        let outside = tmp.path().join("outside/meeting");
        write_session(&outside, "meeting", "outside");
        let local = tmp.path().join("local");
        fs::create_dir_all(local.join("sessions")).unwrap();
        symlink(&outside, local.join("sessions/meeting")).unwrap();

        assert_eq!(
            library
                .open_or_checkout_notebook(revision.item_id, revision.revision_id, &local)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            fs::read_to_string(outside.join("transcript.txt")).unwrap(),
            "outside"
        );
    }

    #[test]
    fn corrupt_item_does_not_hide_readable_shared_notebooks() {
        let temp = tempfile::tempdir().unwrap();
        let library = Library::initialize(&temp.path().join("shared")).unwrap();
        let source = temp.path().join("source");
        write_session(&source, "meeting", "healthy");
        let healthy = library.publish_notebook(&source).unwrap();
        let damaged = Uuid::new_v4();
        let folder = library.revisions(damaged);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(format!("{}.json", Uuid::new_v4())), b"{broken").unwrap();

        let catalog = library.session_catalog().unwrap();
        assert_eq!(catalog.pending_items, 1);
        assert_eq!(catalog.revisions.len(), 1);
        assert_eq!(catalog.revisions[0].revision_id, healthy.revision_id);
        assert!(library.heads(damaged).is_err());
    }

    #[test]
    fn retry_after_manifest_publication_uses_that_revision_as_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::initialize(&tmp.path().join("shared")).unwrap();
        let source = tmp.path().join("local");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("session.json"),
            br#"{"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(source.join("transcript.txt"), "Initial").unwrap();
        let original = library.publish_notebook(&source).unwrap();
        fs::write(source.join("transcript.txt"), "First change").unwrap();
        let interrupted = library
            .stage_revision(original.item_id, Some(original.revision_id), &source)
            .unwrap();
        let state = library.local_state_path(&source);
        save_copy(
            &state,
            &SharedCopy {
                item_id: original.item_id,
                parent: Some(original.revision_id),
                pending: Some(PendingRevision {
                    revision_id: interrupted.revision_id,
                    parent: Some(original.revision_id),
                    files: interrupted.files.clone(),
                }),
            },
        )
        .unwrap();
        library.write_manifest(&interrupted).unwrap();
        fs::write(source.join("transcript.txt"), "Second change").unwrap();
        let recovered = library.publish_notebook(&source).unwrap();
        assert_eq!(recovered.parents, [interrupted.revision_id]);
        assert_eq!(library.branch_tips(original.item_id).unwrap().len(), 1);
    }

    #[test]
    fn local_working_copies_publish_against_their_original_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::initialize(&tmp.path().join("shared")).unwrap();
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(
            first.join("session.json"),
            br#"{"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(first.join("transcript.txt"), "Initial").unwrap();
        let origin = library.publish_notebook(&first).unwrap();
        let copy = library
            .checkout_notebook(origin.item_id, origin.revision_id, &second)
            .unwrap();
        assert_eq!(
            copy,
            second.canonicalize().unwrap().join("sessions/meeting")
        );
        assert_eq!(
            library
                .checkout_notebook(origin.item_id, origin.revision_id, &second)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        fs::write(first.join("transcript.txt"), "Desktop edit").unwrap();
        fs::write(copy.join("transcript.txt"), "Laptop edit").unwrap();
        let desktop = library.publish_notebook(&first).unwrap();
        let laptop = library.publish_notebook(&copy).unwrap();
        assert_eq!(desktop.item_id, laptop.item_id);
        assert_eq!(desktop.parents, vec![origin.revision_id]);
        assert_eq!(laptop.parents, vec![origin.revision_id]);
        assert_eq!(library.branch_tips(origin.item_id).unwrap().len(), 2);
        assert!(
            laptop
                .files
                .keys()
                .all(|file| !file.starts_with(".sonafolio"))
        );
    }

    #[test]
    fn shared_session_list_keeps_both_tips_while_audio_is_pending() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("session");
        let shared = tmp.path().join("shared");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&shared).unwrap();
        fs::write(shared.join("library-id"), Uuid::new_v4().to_string()).unwrap();
        fs::write(
            source.join("session.json"),
            r#"{"id":"test","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(source.join("meta.json"), r#"{"title":"Project Atlas"}"#).unwrap();
        fs::write(source.join("local.flac"), "audio bytes").unwrap();
        let library = Library::open(&shared).unwrap();
        let item = Uuid::new_v4();
        let initial = library.publish(item, None, &source).unwrap();
        for edit in ["first edit", "second edit"] {
            fs::write(source.join("transcript.jsonl"), edit).unwrap();
            library
                .publish(item, Some(initial.revision_id), &source)
                .unwrap();
        }
        fs::remove_file(library.object(&initial.files["local.flac"])).unwrap();
        let sessions = library.session_revisions().unwrap();
        assert_eq!(sessions.len(), 2);
        assert!(
            sessions
                .iter()
                .all(|session| session.title == "Project Atlas" && session.has_conflict)
        );
        assert_eq!(
            library.heads(item).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn revisions_preserve_branches_and_detect_corrupt_objects() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("transcript.jsonl"), "first").unwrap();
        let lib = Library::new(tmp.path().join("shared"), Uuid::new_v4());
        let item = Uuid::new_v4();
        let first = lib.publish(item, None, &source).unwrap();
        fs::write(source.join("transcript.jsonl"), "second").unwrap();
        let second = lib.publish(item, Some(first.revision_id), &source).unwrap();
        fs::write(source.join("transcript.jsonl"), "other").unwrap();
        let other = lib.publish(item, Some(first.revision_id), &source).unwrap();
        assert_eq!(lib.heads(item).unwrap().len(), 2);
        assert_eq!(
            lib.resolve(item, second.revision_id, &[second.revision_id])
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        let resolved = lib
            .resolve(
                item,
                second.revision_id,
                &[second.revision_id, other.revision_id],
            )
            .unwrap();
        assert_eq!(lib.heads(item).unwrap(), vec![resolved]);
        assert_eq!(lib.read_revision(item, other.revision_id).unwrap(), other);
        let dest = tmp.path().join("restored");
        lib.materialize(item, second.revision_id, &dest).unwrap();
        assert_eq!(
            fs::read_to_string(dest.join("transcript.jsonl")).unwrap(),
            "second"
        );
        fs::write(lib.object(second.files.values().next().unwrap()), "corrupt").unwrap();
        assert!(lib.read_revision(item, second.revision_id).is_err());
    }
    #[test]
    fn rejects_unsafe_and_colliding_paths() {
        for path in [
            "source/CON.txt",
            "source/a:b",
            "source//x",
            "source/x.",
            "source/../x",
        ] {
            assert!(!safe_relative(path), "{path}");
        }
        let paths = ["notebook/A.txt".to_string(), "notebook/a.txt".to_string()];
        assert!(validate_paths(paths.iter()).is_err());
        assert!(!allowed_path("settings.json"));
        assert!(!allowed_path("versions/v2/embeddings.json"));
    }

    #[test]
    fn missing_object_leaves_no_destination_and_private_files_are_excluded() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("transcript.jsonl"), "hello").unwrap();
        fs::write(source.join("settings.json"), "secret").unwrap();
        fs::write(source.join("embeddings.json"), "voiceprint").unwrap();
        let lib = Library::new(tmp.path().join("shared"), Uuid::new_v4());
        let item = Uuid::new_v4();
        let revision = lib.publish(item, None, &source).unwrap();
        assert_eq!(revision.files.len(), 1);
        fs::remove_file(lib.object(revision.files.values().next().unwrap())).unwrap();
        let dest = tmp.path().join("result");
        assert!(lib.materialize(item, revision.revision_id, &dest).is_err());
        assert!(!dest.exists());
    }
}
