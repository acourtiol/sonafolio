use crate::{
    Consent, canonical_root, ensure_child_dir, invalid, open_regular_file, validate_existing_file,
};
use localscribe_notebook::Notebook;
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

const MAX_METADATA: u64 = 4 * 1024 * 1024;
const MAX_TRANSCRIPT: u64 = 256 * 1024 * 1024;
const MAX_SIDE_FILE: u64 = 32 * 1024 * 1024;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Admission {
    matter_ids: Vec<String>,
    #[serde(skip)]
    known: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Descriptor {
    id: String,
    ended_at_utc: Option<String>,
    active_version: Option<String>,
    #[serde(default)]
    utc_offset_minutes: i32,
}

pub(crate) struct Entry {
    pub path: PathBuf,
    admission: Admission,
    descriptor: Descriptor,
}

impl Entry {
    pub fn id(&self) -> &str {
        &self.descriptor.id
    }

    pub fn active_version(&self) -> &str {
        self.descriptor.active_version.as_deref().unwrap_or("v1")
    }

    pub fn collections(&self) -> &[String] {
        &self.admission.matter_ids
    }

    pub fn attributable(&self) -> bool {
        self.admission.known
    }

    pub fn date(&self, started_at_utc: Option<&str>) -> String {
        let offset = self
            .descriptor
            .utc_offset_minutes
            .checked_mul(60)
            .and_then(|seconds| UtcOffset::from_whole_seconds(seconds).ok())
            .unwrap_or(UtcOffset::UTC);
        started_at_utc
            .and_then(|raw| OffsetDateTime::parse(raw, &Rfc3339).ok())
            .and_then(|start| start.checked_to_offset(offset))
            .map(|local| format!("{} {:02}:{:02}", local.date(), local.hour(), local.minute()))
            .unwrap_or_default()
    }

    pub fn transcript(&self) -> io::Result<Notebook> {
        let version = self.active_version();
        let version_dir = if version == "v1" {
            self.path.clone()
        } else {
            check_component(version)?;
            let versions = ensure_child_dir(&self.path, "versions", false)?;
            ensure_child_dir(&versions, version, false)?
        };
        let transcript = version_dir.join("transcript.jsonl");
        validate_existing_file(&transcript, MAX_TRANSCRIPT)?;
        for side_file in ["edits.json", "speakers.json"] {
            validate_existing_file(&version_dir.join(side_file), MAX_SIDE_FILE)?;
        }
        let book = Notebook::open_transcript(&self.path)?;
        if book.id != self.id()
            || book.active_version != version
            || book.matter_ids != self.admission.matter_ids
        {
            return Err(invalid("The session changed while it was being read."));
        }
        Ok(book)
    }
}

#[derive(Default)]
pub(crate) struct Catalog {
    pub entries: Vec<Entry>,
    pub unreadable: usize,
}

impl Catalog {
    pub fn scan(root: &Path, consent: &Consent, cancelled: &AtomicBool) -> io::Result<Self> {
        let root = canonical_root(root)?;
        let sessions = match ensure_child_dir(&root, "sessions", false) {
            Ok(path) => path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let mut catalog = Self::default();
        for entry in fs::read_dir(sessions)? {
            check_cancelled(cancelled)?;
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Ok(Some((path, admission))) = admit(&root, name, consent) else {
                continue;
            };
            let attributable = admission.known;
            match describe(path, name, admission) {
                Ok(Some(entry)) => catalog.entries.push(entry),
                Ok(None) => {}
                Err(_) => catalog.unreadable += usize::from(attributable),
            }
        }
        Ok(catalog)
    }

    pub fn one(root: &Path, id: &str, consent: &Consent) -> io::Result<Option<Entry>> {
        let root = canonical_root(root)?;
        let Some((path, admission)) = admit(&root, id, consent)? else {
            return Ok(None);
        };
        describe(path, id, admission)
    }
}

fn admit(root: &Path, id: &str, consent: &Consent) -> io::Result<Option<(PathBuf, Admission)>> {
    if check_component(id).is_err() || !consent.enabled {
        return Ok(None);
    }
    let sessions = ensure_child_dir(root, "sessions", false)?;
    let path = ensure_child_dir(&sessions, id, false)?;
    let admission = match read_json::<Admission>(&path.join("meta.json"), MAX_METADATA) {
        Ok(mut admission) => {
            admission.known = true;
            admission
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Admission::default(),
        Err(error) => return Err(error),
    };
    Ok(consent
        .visible(&admission.matter_ids)
        .then_some((path, admission)))
}

fn describe(path: PathBuf, id: &str, admission: Admission) -> io::Result<Option<Entry>> {
    let descriptor: Descriptor = read_json(&path.join("session.json"), MAX_METADATA)?;
    if descriptor.id != id {
        return Err(invalid(
            "The session identifier does not match its directory.",
        ));
    }
    Ok(descriptor
        .ended_at_utc
        .as_ref()
        .is_some_and(|date| !date.is_empty())
        .then_some(Entry {
            path,
            admission,
            descriptor,
        }))
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path, max: u64) -> io::Result<T> {
    let file = open_regular_file(path, max)?;
    let mut buffer = Vec::new();
    file.take(max + 1).read_to_end(&mut buffer)?;
    if buffer.len() as u64 > max {
        return Err(invalid("An MCP input file exceeds the supported size."));
    }
    serde_json::from_slice(&buffer).map_err(io::Error::other)
}

pub(crate) fn check_component(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.len() > 255
        || name.starts_with('.')
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    {
        return Err(invalid("The requested storage identifier is invalid."));
    }
    Ok(())
}

pub(crate) fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Request cancelled.",
        ));
    }
    Ok(())
}
