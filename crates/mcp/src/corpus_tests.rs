use crate::{Consent, Corpus, audit, protocol::ToolProvider};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

fn write(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn session(root: &Path, id: &str, collections: &[&str], text: &str) -> PathBuf {
    let session = root.join("sessions").join(id);
    write(
        &session.join("session.json"),
        &json!({
            "id": id, "schemaVersion": 4, "startedAtUtc": "2026-10-12T23:00:00Z",
            "endedAtUtc": "2026-10-12T23:30:00Z", "utcOffsetMinutes": 120,
            "durationMs": 1800000, "activeVersion": "v1", "app": "Teams"
        }),
    );
    write(
        &session.join("meta.json"),
        &json!({
            "title": id, "schemaVersion": 2, "matterIds": collections
        }),
    );
    write(
        &session.join("transcript.jsonl"),
        &json!({
            "kind": "segment", "source": "Remote", "seq": 1, "startMs": 0, "endMs": 1500,
            "text": text
        }),
    );
    session
}

#[test]
fn filters_before_disclosure_and_reloads_consent_on_every_tool_call() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let corpus = Corpus::new(path.to_owned(), None);
    let cancelled = AtomicBool::new(false);
    let call = |tool, args| corpus.call(tool, args, &cancelled);
    session(path, "public", &["project"], "Release roadmap authorized");
    session(
        path,
        "mixed-private",
        &["project", "private"],
        "Release roadmap private",
    );
    let broken = session(path, "authorized-broken", &["project"], "Release notes");
    fs::remove_file(broken.join("transcript.jsonl")).unwrap();
    let broken_hidden = session(path, "hidden-broken", &["private"], "Release notes");
    fs::remove_file(broken_hidden.join("transcript.jsonl")).unwrap();
    session(
        path,
        "unassigned",
        &[],
        "Release roadmap outside collections",
    );
    write(
        &path.join("matters/matters.json"),
        &json!({
            "schemaVersion": 2, "matters": [
                {"id": "project", "name": "Product", "reference": "P", "sessionCount": 17},
                {"id": "private", "name": "Private Finance", "sessionCount": 12}
            ]
        }),
    );
    assert_eq!(
        call("list_sessions", json!({})).unwrap_err(),
        "MCP access not enabled in LocalScribe Settings"
    );
    let mut consent = Consent {
        enabled: true,
        allowed_matter_ids: vec!["project".into()],
        allow_unassigned: false,
    };
    consent.save(path).unwrap();
    let search = call("search_transcripts", json!({"query":"roadmap"})).unwrap();
    assert_eq!(search["total_hits"], 1);
    assert_eq!(search["unreadable_sessions"], 1);
    assert_eq!(search["hits"][0]["session_id"], "public");
    assert_eq!(search["hits"][0]["date_local"], "2026-10-13 01:00");
    assert_eq!(search["hits"][0]["matters"][0], "project-P Product");
    let matters = call("list_matters", json!({})).unwrap();
    assert_eq!(matters["matters"][0]["session_count"], 1);
    assert_eq!(matters["matters"].as_array().unwrap().len(), 1);
    let denied = call("read_transcript", json!({"session_id":"mixed-private"})).unwrap_err();
    let missing = call("read_transcript", json!({"session_id":"missing"})).unwrap_err();
    assert_eq!(denied, "not found or not exposed");
    assert_eq!(missing, denied);
    let semantic = call("search_transcripts_semantic", json!({"query":"Plans"})).unwrap();
    assert_eq!(semantic["coverage"]["sessions_eligible"], 1);
    assert_eq!(semantic["coverage"]["unreadable_sessions"], 1);
    consent.allow_unassigned = true;
    consent.save(path).unwrap();
    assert_eq!(call("list_sessions", json!({})).unwrap()["total"], 2);
    consent.enabled = false;
    consent.save(path).unwrap();
    assert_eq!(
        call("read_transcript", json!({"session_id":"public"})).unwrap_err(),
        "MCP access not enabled in LocalScribe Settings"
    );
    let logs = fs::read_dir(audit::directory(path))
        .unwrap()
        .flatten()
        .map(|file| file.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .unwrap();
    let logs = fs::read_to_string(logs).unwrap();
    assert!(!logs.contains("Release roadmap authorized"));
    assert!(!logs.contains("Private Finance"));
}

#[test]
fn cursor_is_bound_to_the_same_scope_and_projected_transcript() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let corpus = Corpus::new(path.to_owned(), None);
    let cancelled = AtomicBool::new(false);
    let transcript = session(path, "meeting", &[], "Example");
    Consent {
        enabled: true,
        allow_unassigned: true,
        ..Consent::default()
    }
    .save(path)
    .unwrap();
    let rows = |text: &str| {
        (1..=6)
            .map(|seq| {
                json!({"kind":"segment","source":"Remote","seq":seq,"startMs":seq*1500,
            "endMs":seq*1500+1000,"text":text.repeat(6000)})
                .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    fs::write(transcript.join("transcript.jsonl"), rows("A")).unwrap();
    let first = corpus
        .call(
            "read_transcript",
            json!({
                "session_id":"meeting","from_seq":2,"to_seq":4
            }),
            &cancelled,
        )
        .unwrap();
    assert_eq!(first["rows"].as_array().unwrap().len(), 2);
    let cursor = first["next_cursor"].clone();
    let request = json!({"session_id":"meeting","from_seq":2,"to_seq":4,"cursor":cursor});
    let second = corpus
        .call("read_transcript", request.clone(), &cancelled)
        .unwrap();
    assert_eq!(second["rows"][0]["seq"], 4);
    assert!(second["next_cursor"].is_null());
    assert!(
        corpus
            .call(
                "read_transcript",
                json!({
                    "session_id":"meeting","cursor":cursor
                }),
                &cancelled
            )
            .unwrap_err()
            .starts_with("Cursor invalid")
    );
    fs::write(transcript.join("transcript.jsonl"), rows("B")).unwrap();
    assert!(
        corpus
            .call("read_transcript", request, &cancelled)
            .unwrap_err()
            .starts_with("Cursor invalid")
    );
}
