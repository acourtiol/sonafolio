//! Content-free monthly audit log of client profiles, tool names, outcomes and counts.

use serde::Serialize;
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};
use time::OffsetDateTime;

const MAX_TOOL_BYTES: usize = 128;
const MAX_LINE_BYTES: usize = 128 * 1024;
const MAX_RESULT_COUNT: usize = i32::MAX as usize;

/// Input values for one MCP call. The audit timestamp is generated during append.
#[derive(Clone, Debug)]
pub struct AuditEntry {
    pub tool: String,
    pub client: crate::Client,
    pub result_count: usize,
    pub result_chars: usize,
    pub outcome: String,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
struct AuditLine<'a> {
    ts_utc: String,
    tool: &'a str,
    client: &'a str,
    result_count: usize,
    result_chars: usize,
    outcome: &'a str,
}

/// Return the configured audit directory without creating it.
pub fn directory(root: &Path) -> PathBuf {
    root.join("mcp").join("audit")
}

/// Append one JSON object followed by one newline to the UTC monthly log. A stable lock file
/// serializes concurrent processes; failed outcomes are forced to contain no returned IDs/counts.
pub fn append(root: &Path, entry: &AuditEntry) -> io::Result<()> {
    validate_entry(entry)?;
    let root = super::canonical_root(root)?;
    let mcp_dir = super::ensure_child_dir(&root, "mcp", true)?;
    let audit_dir = super::ensure_child_dir(&mcp_dir, "audit", true)?;
    let _lock = super::open_lock(&audit_dir.join(".localscribe-audit.lock"))?;
    if audit_dir.canonicalize()? != audit_dir || !audit_dir.starts_with(&root) {
        return Err(super::invalid(
            "The MCP audit folder changed while appending.",
        ));
    }

    let now = OffsetDateTime::now_utc();
    let timestamp = now
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(io::Error::other)?;
    let filename = format!("audit-{:04}{:02}.jsonl", now.year(), u8::from(now.month()));
    let path = audit_dir.join(filename);
    super::validate_existing_file(&path, u64::MAX)?;

    let successful = entry.outcome == "ok";
    let line = AuditLine {
        ts_utc: timestamp,
        tool: &entry.tool,
        client: entry.client.id(),
        result_count: if successful { entry.result_count } else { 0 },
        result_chars: if successful { entry.result_chars } else { 0 },
        outcome: &entry.outcome,
    };
    let mut encoded = serde_json::to_vec(&line).map_err(io::Error::other)?;
    if encoded.len() + 1 > MAX_LINE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The MCP audit entry exceeds the supported line size.",
        ));
    }
    encoded.push(b'\n');

    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    super::validate_file_metadata(&file.metadata()?, u64::MAX)?;
    super::validate_file_metadata(&fs::symlink_metadata(&path)?, u64::MAX)?;
    file.write_all(&encoded)?;
    file.sync_data()?;
    Ok(())
}

fn validate_entry(entry: &AuditEntry) -> io::Result<()> {
    if entry.tool.is_empty()
        || entry.tool.len() > MAX_TOOL_BYTES
        || entry.tool.chars().any(char::is_control)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The MCP audit tool name is invalid.",
        ));
    }
    if !matches!(
        entry.outcome.as_str(),
        "ok" | "denied" | "error" | "cancelled"
    ) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The MCP audit outcome is invalid.",
        ));
    }
    if entry.result_count > MAX_RESULT_COUNT || entry.result_chars > MAX_RESULT_COUNT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "MCP audit result counts exceed the supported range.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, thread};

    fn entry(outcome: &str) -> AuditEntry {
        AuditEntry {
            tool: "search_transcripts".into(),
            client: crate::Client::Custom,
            result_count: 2,
            result_chars: 480,
            outcome: outcome.into(),
        }
    }

    #[test]
    fn appends_snake_case_monthly_lines_without_returned_content() {
        let root = tempfile::tempdir().unwrap();
        append(root.path(), &entry("ok")).unwrap();
        append(root.path(), &entry("denied")).unwrap();
        let now = OffsetDateTime::now_utc();
        let path = directory(root.path()).join(format!(
            "audit-{:04}{:02}.jsonl",
            now.year(),
            u8::from(now.month())
        ));
        let text = fs::read_to_string(path).unwrap();
        let lines = text.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("\"ts_utc\":"));
        assert!(!text.contains("args_json"));
        assert!(!text.contains("session_ids"));
        assert!(lines[0].contains("\"result_chars\":480"));
        assert!(lines[1].contains("\"client\":\"custom\""));
        assert!(lines[1].contains("\"result_count\":0"));
        assert!(lines[1].contains("\"result_chars\":0"));
        assert!(!text.contains("returned transcript"));
    }

    #[test]
    fn concurrent_calls_append_complete_lines() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().to_path_buf();
        let workers = (0..12)
            .map(|_| {
                let root = root_path.clone();
                thread::spawn(move || append(&root, &entry("ok")).unwrap())
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().unwrap();
        }
        let file = fs::read_to_string(
            fs::read_dir(directory(&root_path))
                .unwrap()
                .filter_map(Result::ok)
                .find(|entry| entry.file_name().to_string_lossy().ends_with(".jsonl"))
                .unwrap()
                .path(),
        )
        .unwrap();
        assert_eq!(file.lines().count(), 12);
        for line in file.lines() {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(value["outcome"], "ok");
        }
    }

    #[test]
    fn bounds_counters_and_rejects_linked_audit_paths() {
        let root = tempfile::tempdir().unwrap();
        let mut too_big = entry("ok");
        too_big.result_count = usize::MAX;
        assert_eq!(
            append(root.path(), &too_big).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let external = tempfile::tempdir().unwrap();
            fs::create_dir(root.path().join("mcp")).unwrap();
            symlink(external.path(), root.path().join("mcp/audit")).unwrap();
            assert_eq!(
                append(root.path(), &entry("ok")).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(fs::read_dir(external.path()).unwrap().count(), 0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn linked_month_file_is_rejected_without_appending_outside_the_root() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let mcp = root.path().join("mcp");
        let audit = mcp.join("audit");
        fs::create_dir_all(&audit).unwrap();
        let now = OffsetDateTime::now_utc();
        let target = audit.join(format!(
            "audit-{:04}{:02}.jsonl",
            now.year(),
            u8::from(now.month())
        ));
        let external = tempfile::tempdir().unwrap();
        let outside = external.path().join("audit.jsonl");
        fs::write(&outside, b"prior\n").unwrap();
        symlink(&outside, target).unwrap();
        assert_eq!(
            append(root.path(), &entry("ok")).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read(outside).unwrap(), b"prior\n");
    }
}
