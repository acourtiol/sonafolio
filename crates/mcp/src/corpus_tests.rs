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
        "MCP access not enabled in Sonafolio Settings"
    );
    let mut consent = Consent {
        enabled: true,
        allowed_matter_ids: vec!["project".into()],
        allow_unassigned: false,
        ..Consent::default()
    };
    consent.save(path).unwrap();
    let mut index = sonafolio_library_index::LibraryIndex::open(path).unwrap();
    let listings = sonafolio_notebook::Notebook::discover(path).unwrap();
    index.reconcile(&listings, &cancelled).unwrap();
    drop(index);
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
        "MCP access not enabled in Sonafolio Settings"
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
fn indexed_search_obeys_current_consent_and_can_find_a_new_unindexed_edit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let public = session(root, "public", &["allowed"], "The pilot begins on Friday.");
    session(
        root,
        "closed",
        &["closed"],
        "private-code only belongs to the closed group",
    );
    write(
        &public.join("notebook/notebook.json"),
        &json!({"schemaVersion":1,"notes":"private-code and private notes"}),
    );
    let cancel = AtomicBool::new(false);
    let mut index = sonafolio_library_index::LibraryIndex::open(root).unwrap();
    let scope = sonafolio_notebook::Notebook::discover(root).unwrap();
    assert_eq!(index.reconcile(&scope, &cancel).unwrap().indexed, 2);
    drop(index);
    let consent = Consent {
        enabled: true,
        allowed_matter_ids: vec!["allowed".into()],
        ..Consent::default()
    };
    consent.save(root).unwrap();
    let corpus = Corpus::new(root.to_owned(), None);
    let search = |q: &str| {
        corpus
            .call("search_transcripts", json!({"query":q}), &cancel)
            .unwrap()
    };
    assert_eq!(search("private-code")["total_hits"], 0);
    assert_eq!(search("pilot")["hits"][0]["session_id"], "public");
    write(
        &public.join("transcript.jsonl"),
        &json!({"kind":"segment","source":"Remote","seq":1,"startMs":0,"endMs":1800,"text":"The rehearsal moves to Wednesday."}),
    );
    assert_eq!(search("Wednesday")["hits"][0]["session_id"], "public");
    assert_eq!(search("Friday")["total_hits"], 0);
    Consent {
        allowed_matter_ids: vec!["closed".into()],
        ..consent
    }
    .save(root)
    .unwrap();
    assert_eq!(search("private-code")["hits"][0]["session_id"], "closed");
    assert_eq!(search("Wednesday")["total_hits"], 0);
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

#[test]
fn profiles_snapshots_and_paged_approvals_remain_independent() {
    use crate::Client;
    use sonafolio_notebook::{
        Notebook,
        minutes::{Minutes, Selection},
    };
    let library = tempfile::tempdir().unwrap();
    let root = library.path();
    let path = session(root, "alpha", &["work"], "Transcript-only evidence");
    write(
        &path.join("notebook/notebook.json"),
        &json!({
            "schemaVersion":1,"drafts":[],"notes":"PRIVATE SCRATCHPAD",
            "entries":[{"id":"action1","kind":"Action","text":"Send report","elapsedMs":500,"owner":"Morgan"},
                       {"id":"decision1","kind":"Decision","text":"PRIVATE DECISION","elapsedMs":900}],
            "slides":[{"id":"slide1","ocrText":"PRIVATE SLIDE"}]
        }),
    );
    let book = Notebook::open_transcript(&path).unwrap();
    let notes = Notebook::read_annotations(&path).unwrap();
    let mut choice = Selection {
        summary: true,
        moments: vec!["action1".into()],
        ..Selection::default()
    };
    let minutes = Minutes::prepare(&book, &notes, "Résumé", &choice);
    let cancel = AtomicBool::new(false);
    let claude = Corpus::new(root.to_owned(), None).with_client(Client::Claude);
    let gemini = Corpus::new(root.to_owned(), None).with_client(Client::Gemini);
    let mut consent = Consent {
        enabled: true,
        allowed_matter_ids: vec!["work".into()],
        transcripts: false,
        generated_summaries: false,
        reviewed_minutes: true,
        ..Consent::default()
    };
    consent.save_for(root, Client::Claude).unwrap();
    let get = || json!({"session_id":"alpha"});
    assert!(claude.call("read_minutes", get(), &cancel).is_err());
    Minutes::replace(&path, None, Some(&minutes)).unwrap();
    let first = claude
        .call(
            "read_minutes",
            json!({"session_id":"alpha","limit":1}),
            &cancel,
        )
        .unwrap();
    assert_eq!(first["sections"][0]["text"], "Résumé");
    assert_eq!(first["next_offset"], 1);
    let second = claude
        .call(
            "read_minutes",
            json!({"session_id":"alpha","offset":1,"revision":first["revision"]}),
            &cancel,
        )
        .unwrap();
    assert_eq!(second["sections"][0]["owner"], "Morgan");
    assert!(second["next_offset"].is_null());
    assert!(!format!("{first}{second}").contains("PRIVATE"));
    assert!(
        claude
            .call(
                "read_minutes",
                json!({"session_id":"alpha","offset":1}),
                &cancel
            )
            .is_err()
    );
    assert!(claude.call("read_transcript", get(), &cancel).is_err());
    assert!(gemini.call("read_minutes", get(), &cancel).is_err());
    assert!(!Consent::load(root).enabled);
    assert!(Minutes::replace(&path, Some(minutes.revision), Some(&minutes)).is_err());

    // Explicit consent is the sole path from the private scratchpad to MCP.
    choice.private_notes = true;
    let revised = Minutes::prepare(&book, &notes, "Résumé", &choice);
    assert!(Minutes::replace(&path, None, Some(&revised)).is_err());
    Minutes::replace(&path, Some(minutes.revision), Some(&revised)).unwrap();
    assert!(
        claude
            .call(
                "read_minutes",
                json!({"session_id":"alpha","offset":1,"revision":first["revision"]}),
                &cancel
            )
            .is_err()
    );
    assert!(
        claude
            .call("read_minutes", get(), &cancel)
            .unwrap()
            .to_string()
            .contains("PRIVATE SCRATCHPAD")
    );
    Notebook::save_notes(&path, "PRIVATE SCRATCHPAD", "CHANGED SCRATCHPAD").unwrap();
    assert!(
        !claude
            .call("read_minutes", get(), &cancel)
            .unwrap()
            .to_string()
            .contains("CHANGED")
    );
    consent.reviewed_minutes = false;
    consent.save_for(root, Client::Claude).unwrap();
    assert!(claude.call("read_minutes", get(), &cancel).is_err());
    consent.reviewed_minutes = true;
    consent.save_for(root, Client::Claude).unwrap();
    // In-place transcript corrections invalidate approvals even when the version name is unchanged.
    let edited = fs::read_to_string(path.join("transcript.jsonl"))
        .unwrap()
        .replace("Transcript-only evidence", "Changed evidence");
    fs::write(path.join("transcript.jsonl"), edited).unwrap();
    assert!(claude.call("read_minutes", get(), &cancel).is_err());
    let released = json!({"session_id":"alpha", "revision": revised.revision.to_string()});
    Minutes::replace(&path, Some(revised.revision), None).unwrap();
    assert!(!claude.minutes_are_current(&released, &consent));
    assert!(Minutes::read(&path).unwrap().is_none());
    let logs = fs::read_dir(audit::directory(root))
        .unwrap()
        .flatten()
        .map(|f| f.path())
        .filter(|f| f.extension().is_some_and(|e| e == "jsonl"))
        .map(|f| fs::read_to_string(f).unwrap())
        .collect::<String>();
    for sensitive in [
        "alpha",
        "work",
        "Résumé",
        "PRIVATE",
        "Morgan",
        "Send report",
    ] {
        assert!(!logs.contains(sensitive));
    }
    assert!(logs.contains("claude-desktop"));
}

#[test]
fn summary_permission_exposes_only_current_transcript_generation() {
    let library = tempfile::tempdir().unwrap();
    let root = library.path();
    let path = session(root, "meeting", &[], "Spoken material");
    let summary = |id: &str, day: u8, version: &str, stale: bool, parent: Option<&str>| {
        json!({
            "id":id,"createdAt":format!("2026-04-{day:02}T00:00:00Z"),"sourceTranscriptVersion":version,
            "contentMarkdown":id,"stale":stale,"revisedFrom":parent,"promptVersion":1,
            "model":{"file":"local","sha256":"","backend":"cpu"}
        })
    };
    write(
        &path.join("assistant/summaries.json"),
        &json!({"versions":[
        summary("spoken",1,"v1",false,None),summary("private addition",3,"v1",false,Some("spoken")),
        summary("old transcript",4,"v2",false,None),summary("stale",5,"v1",true,None)]}),
    );
    let mut consent = Consent {
        enabled: true,
        allow_unassigned: true,
        ..Consent::default()
    };
    consent.save(root).unwrap();
    let corpus = Corpus::new(root.to_owned(), None);
    let cancel = AtomicBool::new(false);
    let get = || corpus.call("get_summary", json!({"session_id":"meeting"}), &cancel);
    assert_eq!(get().unwrap()["content_markdown"], "spoken");
    consent.generated_summaries = false;
    consent.save(root).unwrap();
    assert!(get().is_err());
    assert_eq!(
        corpus.call("list_sessions", json!({}), &cancel).unwrap()["sessions"][0]["has_summary"],
        false
    );
}
