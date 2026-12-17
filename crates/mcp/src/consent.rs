//! Disk-backed, opt-in MCP visibility policy. Every load reads the file again so revocation
//! takes effect on the next request rather than remaining cached in a server process.

use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

const SCHEMA_VERSION: u32 = 1;
const MAX_CONSENT_BYTES: u64 = super::MAX_FILE_BYTES;
const MAX_ALLOWED_MATTERS: usize = 10_000;
const MAX_MATTER_ID_BYTES: usize = 256;

/// Client profiles are local configuration choices for stdio launchers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Client {
    #[default]
    Custom,
    Second,
    Third,
    Claude,
    Gemini,
}

impl Client {
    pub const ALL: [Self; 5] = [
        Self::Custom,
        Self::Second,
        Self::Third,
        Self::Claude,
        Self::Gemini,
    ];
    pub fn id(self) -> &'static str {
        match self {
            Self::Custom => "custom",
            Self::Second => "profile-2",
            Self::Third => "profile-3",
            Self::Claude => "claude-desktop",
            Self::Gemini => "gemini-cli",
        }
    }
    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|client| client.id() == id)
    }
    /// Keep old profiles available for revocation without reusing their grants.
    pub fn visible(self, root: Option<&Path>) -> bool {
        !matches!(self, Self::Claude | Self::Gemini)
            || root.is_some_and(|root| root.join("mcp").join(self.file()).is_file())
    }
    fn file(self) -> &'static str {
        match self {
            Self::Custom => "consent.json",
            Self::Second => "consent-2.json",
            Self::Third => "consent-3.json",
            Self::Claude => "consent-claude.json",
            Self::Gemini => "consent-gemini.json",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, rename_all = "snake_case")]
pub struct Consent {
    pub enabled: bool,
    pub allowed_matter_ids: Vec<String>,
    pub allow_unassigned: bool,
    pub reviewed_minutes: bool,
    pub transcripts: bool,
    pub generated_summaries: bool,
}

impl Default for Consent {
    fn default() -> Self {
        Self {
            enabled: false,
            allowed_matter_ids: Vec::new(),
            allow_unassigned: false,
            reviewed_minutes: false,
            transcripts: true,
            generated_summaries: true,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(default, rename_all = "snake_case")]
struct ConsentDocument {
    schema_version: u32,
    enabled: bool,
    allowed_matter_ids: Vec<String>,
    allow_unassigned: bool,
    reviewed_minutes: bool,
    transcripts: bool,
    generated_summaries: bool,
    updated_utc: String,
}

impl Default for ConsentDocument {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            enabled: false,
            allowed_matter_ids: Vec::new(),
            allow_unassigned: false,
            reviewed_minutes: false,
            transcripts: true,
            generated_summaries: true,
            updated_utc: "0001-01-01T00:00:00+00:00".to_owned(),
        }
    }
}

impl Consent {
    /// Re-read consent on every call. Any missing, corrupt, unsafe, or forward-version document
    /// produces the disabled policy, matching the .NET fail-closed behavior.
    pub fn load(root: &Path) -> Self {
        Self::for_client(root, Client::Custom)
    }

    pub fn for_client(root: &Path, client: Client) -> Self {
        load_current(root, client).unwrap_or_default()
    }

    /// Atomically save consent under `<root>/mcp/consent.json`. The timestamp is generated here
    /// rather than trusted from a caller, and the stable lock serializes independent processes.
    pub fn save(&self, root: &Path) -> io::Result<()> {
        self.save_for(root, Client::Custom)
    }

    pub fn save_for(&self, root: &Path, client: Client) -> io::Result<()> {
        validate_consent(self)?;
        let root = super::canonical_root(root)?;
        let mcp_dir = super::ensure_child_dir(&root, "mcp", true)?;
        let _lock = super::open_lock(&mcp_dir.join(".sonafolio-consent.lock"))?;
        // Revalidate the selected directory after acquiring the lock.
        if mcp_dir.canonicalize()? != mcp_dir || !mcp_dir.starts_with(&root) {
            return Err(super::invalid(
                "The MCP consent folder changed while saving.",
            ));
        }
        let path = mcp_dir.join(client.file());
        super::validate_existing_file(&path, MAX_CONSENT_BYTES)?;
        let updated_utc = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .map_err(io::Error::other)?;
        let document = ConsentDocument {
            schema_version: SCHEMA_VERSION,
            enabled: self.enabled,
            allowed_matter_ids: self.allowed_matter_ids.clone(),
            allow_unassigned: self.allow_unassigned,
            reviewed_minutes: self.reviewed_minutes,
            transcripts: self.transcripts,
            generated_summaries: self.generated_summaries,
            updated_utc,
        };
        let mut temporary = NamedTempFile::new_in(&mcp_dir)?;
        serde_json::to_writer_pretty(&mut temporary, &document).map_err(io::Error::other)?;
        temporary.write_all(b"\n")?;
        if temporary.as_file().metadata()?.len() > MAX_CONSENT_BYTES {
            return Err(super::invalid(
                "MCP consent exceeds the supported file size.",
            ));
        }
        temporary.as_file().sync_all()?;
        temporary.persist(&path).map_err(|error| error.error)?;
        Ok(())
    }

    /// A tagged collection is visible only when every tag is allowlisted. Sessions with no tags
    /// require the explicit `allow_unassigned` switch.
    pub fn visible(&self, ids: &[String]) -> bool {
        self.enabled
            && if ids.is_empty() {
                self.allow_unassigned
            } else {
                ids.iter()
                    .all(|id| self.allowed_matter_ids.iter().any(|allowed| allowed == id))
            }
    }
}

fn load_current(root: &Path, client: Client) -> io::Result<Consent> {
    let root = super::canonical_root(root)?;
    let mcp_dir = match super::ensure_child_dir(&root, "mcp", false) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Consent::default()),
        Err(error) => return Err(error),
    };
    let path = mcp_dir.join(client.file());
    let file = match super::open_regular_file(&path, MAX_CONSENT_BYTES) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Consent::default()),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CONSENT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONSENT_BYTES {
        return Err(super::invalid(
            "MCP consent exceeds the supported file size.",
        ));
    }
    let document: ConsentDocument = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if document.schema_version != SCHEMA_VERSION {
        return Ok(Consent::default());
    }
    let consent = Consent {
        enabled: document.enabled,
        allowed_matter_ids: document.allowed_matter_ids,
        allow_unassigned: document.allow_unassigned,
        reviewed_minutes: document.reviewed_minutes,
        transcripts: document.transcripts,
        generated_summaries: document.generated_summaries,
    };
    if validate_consent(&consent).is_err() {
        return Ok(Consent::default());
    }
    // `updated_utc` is informational, but malformed values indicate a corrupt saved document.
    if !document.updated_utc.is_empty()
        && time::OffsetDateTime::parse(&document.updated_utc, &Rfc3339).is_err()
    {
        return Ok(Consent::default());
    }
    Ok(consent)
}

fn validate_consent(consent: &Consent) -> io::Result<()> {
    if consent.allowed_matter_ids.len() > MAX_ALLOWED_MATTERS
        || consent.allowed_matter_ids.iter().any(|id| {
            id.trim().is_empty()
                || id.len() > MAX_MATTER_ID_BYTES
                || id.chars().any(char::is_control)
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "MCP consent contains an invalid matter allowlist.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn generic_profiles_never_inherit_legacy_or_other_client_grants() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert!(!Client::Claude.visible(Some(root)));
        let enabled = Consent {
            enabled: true,
            allowed_matter_ids: vec!["Matter-A".into()],
            ..Consent::default()
        };
        enabled.save_for(root, Client::Claude).unwrap();
        assert!(Client::Claude.visible(Some(root)));
        assert!(!Client::Gemini.visible(Some(root)));
        for profile in [Client::Custom, Client::Second, Client::Third] {
            assert!(profile.visible(Some(root)));
            assert_eq!(Client::parse(profile.id()), Some(profile));
            assert!(!Consent::for_client(root, profile).enabled);
            enabled.save_for(root, profile).unwrap();
            assert!(Consent::for_client(root, profile).enabled);
        }
    }

    #[test]
    fn absent_corrupt_and_newer_consent_are_disabled() {
        let root = tempfile::tempdir().unwrap();
        assert!(!Consent::load(root.path()).enabled);
        let mcp = root.path().join("mcp");
        fs::create_dir(&mcp).unwrap();
        let path = mcp.join("consent.json");
        fs::write(&path, "{broken").unwrap();
        assert!(!Consent::load(root.path()).enabled);
        fs::write(
            &path,
            r#"{"schema_version":2,"enabled":true,"allowed_matter_ids":["matter-1"]}"#,
        )
        .unwrap();
        assert!(!Consent::load(root.path()).enabled);
    }

    #[test]
    fn save_roundtrips_snake_case_timestamp_and_live_revocation() {
        let root = tempfile::tempdir().unwrap();
        let enabled = Consent {
            enabled: true,
            allowed_matter_ids: vec!["Matter-A".to_owned()],
            allow_unassigned: true,
            ..Consent::default()
        };
        enabled.save(root.path()).unwrap();
        let path = root.path().join("mcp/consent.json");
        let json = fs::read_to_string(&path).unwrap();
        for field in [
            "\"schema_version\": 1",
            "\"allowed_matter_ids\"",
            "\"allow_unassigned\": true",
            "\"updated_utc\"",
        ] {
            assert!(json.contains(field), "missing {field}");
        }
        assert_eq!(
            Consent::load(root.path()).allowed_matter_ids,
            vec!["Matter-A".to_owned()]
        );
        Consent {
            enabled: false,
            ..enabled
        }
        .save(root.path())
        .unwrap();
        assert!(!Consent::load(root.path()).enabled);
    }

    #[test]
    fn all_matter_tags_must_be_allowed_and_unassigned_is_explicit() {
        let consent = Consent {
            enabled: true,
            allowed_matter_ids: vec!["m-1".to_owned()],
            allow_unassigned: false,
            ..Consent::default()
        };
        assert!(consent.visible(&["m-1".into()]));
        assert!(!consent.visible(&["m-1".into(), "m-2".into()]));
        assert!(!consent.visible(&[]));
        assert!(!consent.visible(&["M-1".into()]));
        assert!(
            Consent {
                allow_unassigned: true,
                ..consent
            }
            .visible(&[])
        );
    }

    #[cfg(unix)]
    #[test]
    fn linked_mcp_paths_fail_closed_and_save_does_not_follow_them() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        fs::write(external.path().join("consent.json"), "{}").unwrap();
        symlink(external.path(), root.path().join("mcp")).unwrap();
        assert!(!Consent::load(root.path()).enabled);
        let error = Consent {
            enabled: true,
            ..Default::default()
        }
        .save(root.path())
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            fs::read_to_string(external.path().join("consent.json")).unwrap(),
            "{}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn linked_consent_file_is_disabled_and_never_replaced_or_followed() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let mcp = root.path().join("mcp");
        fs::create_dir(&mcp).unwrap();
        let external = tempfile::tempdir().unwrap();
        let outside = external.path().join("consent.json");
        fs::write(
            &outside,
            r#"{"schema_version":1,"enabled":true,"allowed_matter_ids":["m-1"]}"#,
        )
        .unwrap();
        symlink(&outside, mcp.join("consent.json")).unwrap();
        assert!(!Consent::load(root.path()).enabled);
        assert_eq!(
            Consent {
                enabled: true,
                ..Default::default()
            }
            .save(root.path())
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidData
        );
        assert!(
            fs::symlink_metadata(mcp.join("consent.json"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            fs::read_to_string(outside)
                .unwrap()
                .contains("\"enabled\":true")
        );
    }
}
