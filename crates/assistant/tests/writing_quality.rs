//! Opt-in bilingual qualification through the same meeting workflows used by the desktop.
use serde_json::json;
use sonafolio_assistant::{
    SummaryGenerator, SummaryRequest, SummaryRuntime, TranscriptLine, question, recap,
};
use sonafolio_notebook::Notebook;
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

#[test]
#[ignore = "requires SONAFOLIO_TEST_ASSISTANT_EXE and SONAFOLIO_TEST_ASSISTANT_MODEL"]
fn bilingual_outcomes_and_follow_up_on_a_real_model() {
    let exe = std::env::var_os("SONAFOLIO_TEST_ASSISTANT_EXE").unwrap();
    let model = PathBuf::from(std::env::var_os("SONAFOLIO_TEST_ASSISTANT_MODEL").unwrap());
    let mut runtime = SummaryRuntime::new(exe);
    runtime.gpu_layers = Some(99);
    let dir = tempfile::tempdir().unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let transcript: Vec<_> = [
        ("Nora", "For the Atlas pilot I suggest 12 June. The proposed budget is 18,000 euros, pending approval."),
        ("Idriss", "We confirmed 19 June for the Atlas pilot. It replaces 12 June."),
        ("Idriss", "I will send the quote on 16 June. We have no owner for the rollout."),
    ].into_iter().enumerate().map(|(i, (name, text))| TranscriptLine {
        at_ms: (i as u64 + 1) * 10_000, speaker: name.into(), text: text.into(), marker: false,
    }).collect();
    fs::write(dir.path().join("session.json"), r#"{"schemaVersion":4,"id":"atlas-fixture","activeVersion":"v1","endedAtUtc":"2026-06-08T10:01:00Z"}"#).unwrap();
    let rows = transcript
        .iter()
        .enumerate()
        .map(|(i, row)| {
            json!({
                "seq": i, "kind":"segment", "source":"Local", "startMs":row.at_ms,
                "endMs":row.at_ms + 1000, "text":format!("{}: {}", row.speaker, row.text),
            })
            .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(dir.path().join("transcript.jsonl"), rows).unwrap();
    let book = Notebook::open(dir.path()).unwrap();

    let summary = SummaryGenerator::generate_and_append(
        SummaryRequest {
            matter_ids: &book.matter_ids,
            session_id: &book.id,
            session_dir: dir.path(),
            transcript_version: &book.active_version,
            transcript: &transcript,
            source_language: Some("English"),
            requested_language: Some("French"),
            model_name: "Qualification",
            model_path: &model,
            model_sha256: "",
            model_context: 8192,
        },
        &runtime,
        cancelled.clone(),
        |_| {},
    )
    .unwrap()
    .content_markdown;
    println!("French summary\n{summary}");
    let draft = recap::generate_and_append(
        recap::DraftRequest {
            session_dir: dir.path(),
            notebook: &book,
            requested_language: Some("English"),
            model_path: &model,
            model_sha256: None,
            model_context: 8192,
            template: recap::RecapTemplate::Default,
            previous_structure: &[],
        },
        &runtime,
        cancelled.clone(),
        |_| {},
    )
    .unwrap()
    .text;
    println!("English recap\n{draft}");

    let mut thread = None;
    let mut answers = Vec::new();
    for query in [
        "Which date was confirmed for the Atlas pilot?",
        "Et pour le devis, qui s’en charge et quand ?",
        "Which bank approved a loan for Atlas?",
    ] {
        let (log, id) = question::answer(
            question::QuestionRequest {
                scope_dir: dir.path(),
                notebooks: std::slice::from_ref(&book),
                unavailable_session_ids: &[],
                thread_id: thread.as_deref(),
                question: query,
                model_path: &model,
                model_sha256: None,
                model_context: 8192,
            },
            &runtime,
            &cancelled,
            |_| {},
        )
        .unwrap();
        let turn = log
            .chats
            .iter()
            .find(|t| t.id == id)
            .unwrap()
            .turns
            .last()
            .unwrap();
        println!("{query}\n{}", turn.answer_markdown);
        answers.push(turn.clone());
        thread = Some(id);
    }

    assert!(
        summary.contains("19 juin") && summary.contains("16 juin") && summary.contains("Idriss")
    );
    let french = summary.to_lowercase();
    assert!(french.contains("## résumé"));
    assert!(!summary.contains('«') && !summary.contains('“') && !summary.contains('"'));
    assert_eq!(summary.lines().filter(|l| l.starts_with("## ")).count(), 4);
    assert!(
        [
            "propos",
            "approuv",
            "attente",
            "valid",
            "envisag",
            "à confirmer"
        ]
        .iter()
        .any(|w| french.contains(w))
    );
    let english = draft.to_lowercase();
    assert!(!english.contains("slide"));
    assert!(
        (english.contains("19 june") || english.contains("june 19")) && english.contains("idriss")
    );
    assert!(
        ["propos", "pending", "approval", "unapproved"]
            .iter()
            .any(|w| english.contains(w))
    );
    assert!(draft.contains("[00:00:20]") || draft.contains("[00:00:30]"));
    for turn in &answers[..2] {
        let claims: Vec<_> = turn.lines.iter().filter(|l| l.is_claim).collect();
        assert!(!claims.is_empty());
        assert!(
            claims
                .iter()
                .all(|l| !l.unverifiable && l.chips.iter().any(|c| c.verified))
        );
    }
    assert!(answers[0].answer_markdown.contains("19"));
    assert!(
        !answers[0]
            .answer_markdown
            .to_lowercase()
            .contains("19 juin")
    );
    assert!(
        !answers[1]
            .answer_markdown
            .to_lowercase()
            .contains("rollout")
    );
    assert!(answers[1].answer_markdown.to_lowercase().contains("juin"));
    assert!(
        answers[1].answer_markdown.contains("16") && answers[1].answer_markdown.contains("Idriss")
    );
    let abstention = &answers[2];
    assert_eq!(abstention.unverifiable_claims, 0);
    assert!(
        abstention
            .lines
            .iter()
            .all(|l| !l.is_claim && l.chips.is_empty())
    );
    assert!(!abstention.answer_markdown.contains("[NO_EVIDENCE]"));
    assert_eq!(
        abstention.answer_markdown,
        "The meeting evidence I reviewed doesn’t answer that question."
    );
}
