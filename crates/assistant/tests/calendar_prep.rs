//! Opt-in end-to-end qualification against an installed local llama.cpp runtime.
//! The fixture is synthetic and creates all notebook data under a fresh temp dir.

use sonafolio_assistant::{SummaryRuntime, meeting_prep};
use sonafolio_notebook::NotebookListing;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

fn fixture_notebook(root: &Path) -> NotebookListing {
    let path = root.join("synthetic-previous-meeting");
    fs::create_dir_all(path.join("notebook")).unwrap();
    fs::write(
        path.join("notebook/notebook.json"),
        r#"{"schemaVersion":1,"notes":"Le budget de 18 000 euros reste une proposition et attend la validation de la cliente."}"#,
    )
    .unwrap();
    fs::write(path.join("session.json"), r#"{"schemaVersion":4,"id":"synthetic-borealys-previous","activeVersion":"v1","endedAtUtc":"2026-06-10T09:30:00Z"}"#).unwrap();
    fs::write(path.join("transcript.jsonl"), r#"{"seq":0,"kind":"segment","source":"Local","startMs":1000,"endMs":2000,"text":"Pour Boréalys, Maëlle Le Guen a confirmé une livraison pour le 19 juin. Idriss transmettra le devis le 16 juin."}"#).unwrap();
    NotebookListing {
        id: "synthetic-borealys-previous".into(),
        calendar_series_id: None,
        path,
        title: "Boréalys — réunion de préparation précédente".into(),
        started_at_utc: Some("2026-06-10T09:00:00Z".into()),
        utc_offset_minutes: Some(120),
        duration_ms: 30 * 60 * 1000,
        app: "qualification-fixture".into(),
        imported_format: None,
        system_audio: false,
        matter_ids: Vec::new(),
        tags: Vec::new(),
        unassigned_speakers: 0,
        archived: false,
        recovered: false,
        edited: false,
        diarised: false,
    }
}

/// Run with `cargo test -p sonafolio-assistant --test calendar_prep -- --ignored --nocapture`
/// after setting `SONAFOLIO_TEST_ASSISTANT_EXE` and `SONAFOLIO_TEST_ASSISTANT_MODEL`.
#[test]
#[ignore = "requires a local llama.cpp runtime and a public local GGUF model"]
fn native_local_meeting_prep_uses_only_synthetic_invite_and_notebook() {
    let executable = PathBuf::from(
        std::env::var_os("SONAFOLIO_TEST_ASSISTANT_EXE")
            .expect("set SONAFOLIO_TEST_ASSISTANT_EXE to the packaged llama-cli executable"),
    );
    let model = PathBuf::from(
        std::env::var_os("SONAFOLIO_TEST_ASSISTANT_MODEL")
            .expect("set SONAFOLIO_TEST_ASSISTANT_MODEL to a public local GGUF model"),
    );
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture_notebook(fixture.path());
    let invitation = "Réunion de suivi Boréalys, le 7 décembre 2026 à 10 h. Participants : Maëlle Le Guen et Idriss. Objectif annoncé : vérifier le devis et discuter de la validation du budget.";
    let mut runtime = SummaryRuntime::new(executable);
    runtime.gpu_layers = Some(99);
    runtime.attempt_timeout = Duration::from_secs(900);
    runtime.job_timeout = Duration::from_secs(1800);

    let brief = meeting_prep::generate(
        meeting_prep::Request {
            agenda: "",
            invitation,
            sources: &[source],
            output_language: "French",
            model: &model,
            expected_sha256: None,
        },
        &runtime,
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();

    println!("Synthetic French meeting brief:\n{}", brief.text);
    assert_eq!(brief.sources.len(), 1);
    assert_eq!(brief.sources[0].id, "synthetic-borealys-previous");
    let normalized = brief.text.to_lowercase().replace('\u{202f}', " ");
    assert!(
        normalized.contains("boréalys"),
        "brief should identify its project"
    );
    assert!(
        normalized.contains("19 juin"),
        "brief should preserve the confirmed delivery date"
    );
    assert!(
        normalized.contains("proposition")
            || normalized.contains("à valider")
            || normalized.contains("non validé"),
        "brief should preserve the budget's unapproved status"
    );
    assert!(
        normalized.contains("question") || normalized.contains('?'),
        "brief should offer a question to bring to the meeting"
    );
}
