//! Optional, device-qualified accelerators. Only built-in profiles can select
//! a model or executable. A qualification record never supplies a command.
use crate::{SummaryRuntime, live};
use serde::Deserialize;
use sonafolio_speech::managed_runtime::fastflowlm::assistant as amd;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub mod setup;

pub fn enable(root: &Path, enabled: bool) -> std::io::Result<()> {
    let path = root.join("litert/disabled");
    if enabled {
        if let Err(e) = std::fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e);
        }
        UNAVAILABLE.store(false, Ordering::Relaxed);
    } else {
        std::fs::write(path, b"")?;
    }
    Ok(())
}

pub fn failed_this_session() -> bool {
    UNAVAILABLE.load(Ordering::Relaxed)
}

#[derive(Deserialize)]
struct Profile<'a> {
    repository: &'a str,
    revision: &'a str,
    file: &'a str,
    backend: &'a str,
    targets: Vec<&'a str>,
    sha256: &'a str,
    size: u64,
}

const LIVE_LIMIT: Duration = Duration::from_secs(15);
static UNAVAILABLE: AtomicBool = AtomicBool::new(false);

pub struct Accelerator {
    pub runtime: SummaryRuntime,
    pub model: PathBuf,
    pub sha256: &'static str,
    pub context: u32,
}

fn profile(name: &str, target: &str) -> Option<Profile<'static>> {
    if let Some(model) = amd::model(name) {
        let targets = vec!["windows-x86_64", "linux-x86_64"];
        if !targets.contains(&target) {
            return None;
        }
        let (size, sha256) = model.weights();
        return Some(Profile {
            repository: model.repository,
            revision: model.revision,
            file: "model.q4nx",
            backend: match name {
                "amd-12b" => "fastflowlm-12b",
                "amd-e4b" => "fastflowlm-e4b",
                _ => "fastflowlm-e2b",
            },
            targets,
            sha256,
            size,
        });
    }
    let mut profiles: std::collections::HashMap<&str, Profile<'static>> =
        serde_json::from_str(include_str!("../../../build/LiteRT.json")).ok()?;
    profiles
        .remove(name)
        .filter(|p| p.targets.contains(&target))
}

pub(super) fn capacity(backend: &str) -> Option<u32> {
    match backend {
        "litert-intel" | "litert-qualcomm" => Some(4096),
        "litert-apple" | "litert-nvidia" | "litert-intel-12b" | "fastflowlm-e2b"
        | "fastflowlm-e4b" | "fastflowlm-12b" => Some(32768),
        _ => None,
    }
}

fn installed(root: &Path) -> Option<Accelerator> {
    installed_for(
        root,
        &format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
    )
}

fn installed_for(root: &Path, target: &str) -> Option<Accelerator> {
    let root = root.join("litert");
    if root.join("disabled").exists() {
        return None;
    }
    let name = std::fs::read_to_string(root.join("active")).ok()?;
    let p = profile(name.trim(), target)?;
    let dir = root.join(name.trim());
    let (executable, model) = if p.backend.starts_with("fastflowlm-") {
        (
            amd::executable(&dir),
            dir.join("models").join(p.repository).join(p.file),
        )
    } else {
        (setup::interpreter(&dir), dir.join("gemma.litertlm"))
    };
    if !executable.is_file()
        || model.metadata().ok()?.len() != p.size
        || std::fs::read_to_string(dir.join("qualified")).ok()?.trim() != p.sha256
    {
        return None;
    }
    let mut runtime = SummaryRuntime::new(executable).expecting_backend(p.backend);
    runtime.attempt_timeout = LIVE_LIMIT;
    runtime.job_timeout = Duration::from_secs(19);
    Some(Accelerator {
        runtime,
        model,
        sha256: p.sha256,
        context: capacity(p.backend)?,
    })
}

// A large context window alone doesn't qualify a small model for final drafts.
fn full_task_backend(backend: &str) -> bool {
    matches!(
        backend,
        "litert-intel-12b" | "litert-nvidia" | "fastflowlm-12b"
    )
}

/// Compare only successful measurements of the same task. Older qualified
/// installations predate the timing file and retain their previous priority.
pub fn eligible(
    root: &Path,
    task: crate::calibration::Task,
    live: bool,
    alternative_ms: Option<u64>,
) -> bool {
    if failed_this_session() {
        return false;
    }
    let Some(a) = installed(root) else {
        return false;
    };
    let Some(backend) = a.runtime.expected_backend else {
        return false;
    };
    if !live && !full_task_backend(backend) {
        return false;
    }
    let Some(dir) = a.model.parent() else {
        return false;
    };
    let dir = if backend.starts_with("fastflowlm-") {
        dir.parent().and_then(Path::parent).unwrap_or(dir)
    } else {
        dir
    };
    let bytes = match std::fs::read(dir.join("timings.json")) {
        Ok(bytes) => bytes,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    let Ok(data) = serde_json::from_slice::<Vec<crate::calibration::Measurement>>(&bytes) else {
        return false;
    };
    let Some(sample) = data.iter().find(|m| m.backend == backend && m.task == task) else {
        return false;
    };
    let ms = sample
        .inference_ms
        .saturating_add(sample.load_ms.unwrap_or(0));
    (!live || Duration::from_millis(ms) <= a.runtime.attempt_timeout)
        && alternative_ms.is_none_or(|other| ms <= other)
}

pub fn full_assistant(root: &Path) -> Option<Accelerator> {
    if failed_this_session() {
        return None;
    }
    let mut a = installed(root)?;
    if !a.runtime.expected_backend.is_some_and(full_task_backend) {
        return None;
    }
    // Restore the ordinary writing deadlines. Live requests have much shorter deadlines.
    a.runtime =
        SummaryRuntime::new(a.runtime.executable).expecting_backend(a.runtime.expected_backend?);
    Some(a)
}

pub(super) fn record_failure(backend: Option<&str>) {
    if backend.is_some_and(full_task_backend) {
        UNAVAILABLE.store(true, Ordering::Relaxed);
    }
}

// A model change requires rebuilding the entire prompt with the new context
// budget and verifying that model independently.
pub fn run_live(
    root: Option<&Path>,
    request: live::Request<'_>,
    fallback: &SummaryRuntime,
    cancel: Arc<AtomicBool>,
    expand: bool,
) -> Result<live::Output, crate::SummaryError> {
    run_candidate(
        root.and_then(installed),
        request,
        fallback,
        cancel,
        expand,
        &UNAVAILABLE,
    )
}

fn run_candidate(
    candidate: Option<Accelerator>,
    request: live::Request<'_>,
    fallback: &SummaryRuntime,
    cancel: Arc<AtomicBool>,
    expand: bool,
    unavailable: &AtomicBool,
) -> Result<live::Output, crate::SummaryError> {
    let generate = if expand {
        live::expand_notes
    } else {
        live::generate
    };
    let start = Instant::now();
    if !unavailable.load(Ordering::Relaxed)
        && !cancel.load(Ordering::Acquire)
        && let Some(a) = candidate
    {
        let mut a = a;
        a.runtime.job_timeout = a.runtime.job_timeout.min(fallback.job_timeout);
        let accelerated = live::Request {
            model: &a.model,
            sha256: Some(a.sha256),
            context: a.context,
            ..request
        };
        match generate(accelerated, &a.runtime, cancel.clone()) {
            Ok(output) => return Ok(output),
            Err(crate::SummaryError::Cancelled) => return Err(crate::SummaryError::Cancelled),
            Err(_) => unavailable.store(true, Ordering::Relaxed),
        }
    }
    let mut runtime = fallback.clone();
    runtime.job_timeout = runtime.job_timeout.saturating_sub(start.elapsed());
    generate(request, &runtime, cancel)
}

/// Keep the usual assistant for live-only accelerators. A fallback
/// regenerates from the notebook so its evidence budget and provenance match.
pub fn automatic_recap(
    root: Option<&Path>,
    request: crate::recap::DraftRequest<'_>,
    fallback: &SummaryRuntime,
    cancel: Arc<AtomicBool>,
) -> Result<sonafolio_notebook::NotebookDraft, crate::SummaryError> {
    routed_recap(root, request, fallback, cancel, |_| {}, true)
}

pub fn routed_recap(
    root: Option<&Path>,
    request: crate::recap::DraftRequest<'_>,
    fallback: &SummaryRuntime,
    cancel: Arc<AtomicBool>,
    mut progress: impl FnMut(crate::SummaryPhase),
    automatic: bool,
) -> Result<sonafolio_notebook::NotebookDraft, crate::SummaryError> {
    use crate::{SummaryError, recap::generate_and_append_inner};
    let start = Instant::now();
    if !cancel.load(Ordering::Acquire)
        && let Some(mut a) = root.and_then(full_assistant)
        && a.context >= request.model_context.max(8192)
    {
        // Long 12B drafts on XDNA2 can take several minutes. Reserve time
        // for the regular assistant if the accelerator cannot finish.
        let (attempt, job) = if a.runtime.expected_backend == Some("fastflowlm-12b") {
            (420, 600)
        } else {
            (60, 120)
        };
        a.runtime.job_timeout = Duration::from_secs(job).min(fallback.job_timeout);
        a.runtime.attempt_timeout = Duration::from_secs(attempt);
        let accelerated = crate::recap::DraftRequest {
            model_path: &a.model,
            model_sha256: Some(a.sha256),
            model_context: a.context,
            ..request
        };
        match generate_and_append_inner(
            accelerated,
            &a.runtime,
            cancel.clone(),
            &mut progress,
            automatic,
        ) {
            Err(
                SummaryError::Startup(_)
                | SummaryError::Generation(_)
                | SummaryError::Invalid(_)
                | SummaryError::Deadline,
            ) => UNAVAILABLE.store(true, Ordering::Relaxed),
            // Never replay an interrupted or potentially partially written draft.
            result => return result,
        }
    }
    let mut runtime = fallback.clone();
    runtime.job_timeout = runtime.job_timeout.saturating_sub(start.elapsed());
    generate_and_append_inner(request, &runtime, cancel, &mut progress, automatic)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn failed_acceleration_rebuilds_the_request_with_the_original_model() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let fallback = tmp.path().join("cli");
        let model = tmp.path().join("fallback.gguf");
        fs::write(&model, "model").unwrap();
        fs::write(
            &fallback,
            r#"#!/bin/sh
case "$2" in *fallback.gguf) ;; *) exit 1 ;; esac
while [ "$1" != "-o" ]; do shift; done
printf '%s\n' '[1] Elena deploys Friday.' '<!-- SONAFOLIO_SUMMARY_COMPLETE -->' > "$2"
"#,
        )
        .unwrap();
        fs::set_permissions(&fallback, fs::Permissions::from_mode(0o700)).unwrap();
        let runtime = SummaryRuntime::new(fallback);
        let rows = [crate::TranscriptLine {
            at_ms: 45,
            speaker: String::new(),
            text: "Elena deploys Friday.".into(),
            marker: false,
        }];
        let request = || live::Request {
            transcript: &rows,
            prior: &[],
            question: None,
            language: Some("English"),
            model: &model,
            sha256: None,
            context: 8192,
        };
        let unavailable = AtomicBool::new(false);
        let broken = Accelerator {
            runtime: SummaryRuntime::new("missing"),
            model: tmp.path().join("missing.litertlm"),
            context: 4096,
            sha256: "invalid",
        };
        let out = run_candidate(
            Some(broken),
            request(),
            &runtime,
            Arc::default(),
            false,
            &unavailable,
        )
        .unwrap();
        assert!(unavailable.load(Ordering::Acquire));
        assert_eq!(out.items[0].at_ms, Some(45));
        let cancelled = Arc::new(AtomicBool::new(true));
        assert!(matches!(
            run_candidate(None, request(), &runtime, cancelled, false, &unavailable),
            Err(crate::SummaryError::Cancelled)
        ));
    }

    #[test]
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn qualified_apple_model_is_live_only_even_at_32k() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("litert/apple");
        let p = profile("apple", "macos-aarch64").unwrap();
        let python = setup::interpreter(&folder);
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(python, "fixture").unwrap();
        std::fs::File::create(folder.join("gemma.litertlm"))
            .unwrap()
            .set_len(p.size)
            .unwrap();
        std::fs::write(folder.join("qualified"), p.sha256).unwrap();
        std::fs::write(root.path().join("litert/active"), "apple").unwrap();
        assert_eq!(installed(root.path()).unwrap().context, 32768);
        assert!(full_assistant(root.path()).is_none());
        use crate::calibration::Task;
        let allowed = |task, live, ms| eligible(root.path(), task, live, ms);
        assert!(allowed(Task::Question, true, None));
        assert!(!allowed(Task::Summary, false, None));
        let trial = crate::calibration::Measurement {
            task: Task::Question,
            backend: p.backend.into(),
            load_ms: Some(500),
            inference_ms: 3500,
            peak_gpu_bytes: None,
            peak_process_bytes: None,
            gpu_buffer_bytes: None,
        };
        std::fs::write(
            folder.join("timings.json"),
            serde_json::to_vec(&[trial]).unwrap(),
        )
        .unwrap();
        assert!(allowed(Task::Question, true, Some(5000)));
        assert!(!allowed(Task::Question, true, Some(3900)));
        assert!(!allowed(Task::Summary, true, None));
    }

    #[test]
    fn amd_uses_the_pinned_runtime_and_catalog_layout() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("litert");
        let dir = base.join("amd-12b");
        let model = amd::model("amd-12b").unwrap();
        let weights = dir.join("models").join(model.repository).join("model.q4nx");
        let exe = amd::executable(&dir);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::create_dir_all(weights.parent().unwrap()).unwrap();
        std::fs::write(&exe, "fixture").unwrap();
        std::fs::File::create(&weights)
            .unwrap()
            .set_len(model.weights().0)
            .unwrap();
        std::fs::write(base.join("active"), "amd-12b").unwrap();
        let resolve = || installed_for(root.path(), "linux-x86_64");
        assert!(resolve().is_none());
        std::fs::write(dir.join("qualified"), model.weights().1).unwrap();
        let selected = resolve().unwrap();
        assert_eq!(selected.runtime.executable, exe);
        assert_eq!(selected.model, weights);
        assert_eq!(selected.context, 32768);
        assert!(installed_for(root.path(), "macos-aarch64").is_none());
        std::fs::write(base.join("disabled"), "").unwrap();
        assert!(resolve().is_none());
    }

    #[test]
    fn restrict_profiles_to_their_native_hosts() {
        for (key, host) in [
            ("apple", "macos-aarch64"),
            ("intel-lnl", "windows-x86_64"),
            ("intel-ptl", "windows-x86_64"),
            ("intel-ptl-12b", "windows-x86_64"),
            ("intel-lnl-12b", "windows-x86_64"),
            ("amd-e2b", "linux-x86_64"),
            ("amd-e4b", "windows-x86_64"),
            ("amd-12b", "linux-x86_64"),
            ("amd-12b", "windows-x86_64"),
            ("qualcomm", "windows-aarch64"),
            ("nvidia", "linux-x86_64"),
            ("nvidia", "windows-x86_64"),
        ] {
            let p = profile(key, host).unwrap();
            assert_eq!(
                full_task_backend(p.backend),
                matches!(
                    key,
                    "intel-ptl-12b" | "intel-lnl-12b" | "amd-12b" | "nvidia"
                )
            );
            let short = matches!(key, "qualcomm" | "intel-lnl" | "intel-ptl");
            assert_eq!(capacity(p.backend), Some(if short { 4096 } else { 32768 }));
            assert_eq!(hex::decode(p.sha256).unwrap().len(), 32);
            assert!(profile(key, "linux-aarch64").is_none());
        }
        assert!(profile("../apple", "macos-aarch64").is_none());
        assert!(profile("qualcomm", "windows-x86_64").is_none());
        assert!(profile("intel-ptl", "windows-aarch64").is_none());
    }
}

#[cfg(test)]
mod integration {
    use super::*;
    use crate::TranscriptLine;

    #[test]
    #[ignore = "requires a qualified local LiteRT profile"]
    fn calibrate_qualified_accelerator() {
        let root = PathBuf::from(std::env::var_os("SONAFOLIO_TEST_LITERT").unwrap());
        let a = installed(&root).unwrap();
        let cancel = AtomicBool::new(false);
        crate::calibration::verify_model(&a.runtime, &a.model, a.sha256, &cancel).unwrap();
        let dir = a.model.parent().unwrap();
        let dir = if a
            .runtime
            .expected_backend
            .unwrap()
            .starts_with("fastflowlm-")
        {
            dir.parent().unwrap().parent().unwrap()
        } else {
            dir
        };
        setup::measure_tasks(dir, &a.model, a.runtime.expected_backend.unwrap(), &cancel).unwrap();
        let timings = std::fs::read_to_string(dir.join("timings.json")).unwrap();
        println!("{timings}");
        assert!(eligible(
            &root,
            crate::calibration::Task::Question,
            true,
            None
        ));
    }

    #[test]
    #[ignore = "requires a qualified local LiteRT profile"]
    fn long_live_question_uses_the_accelerator_window() {
        let root = PathBuf::from(std::env::var_os("SONAFOLIO_TEST_LITERT").unwrap());
        let a = installed(&root).unwrap();
        assert_eq!(a.context, 32768);
        let mut rows: Vec<_> = (1..=340).map(|i| TranscriptLine {
            at_ms: i*10000,
            speaker: String::new(),
            text: format!("Item {i}. The warehouse team discussed packaging materials, delivery costs and the next inventory review."),
            marker: false,
        }).collect();
        rows[176].text = "The confirmed launch date for Tealium is July 17.".into();
        let start = Instant::now();
        let answer = run_live(
            Some(&root),
            live::Request {
                transcript: &rows,
                prior: &[],
                question: Some("What is the confirmed launch date for Tealium?"),
                language: Some("English"),
                model: &a.model,
                sha256: Some(a.sha256),
                context: 8192,
            },
            &SummaryRuntime::new("no-fallback"),
            Arc::default(),
            false,
        )
        .unwrap();
        println!(
            "{} rows in {:?}, {:?}",
            answer.consumed_rows,
            start.elapsed(),
            answer.items
        );
        assert_eq!(answer.consumed_rows, rows.len());
        assert!(
            answer.items.iter().any(|i| i.at_ms == Some(1770000)
                && i.text.contains("July")
                && i.text.contains("17"))
        );
    }

    #[test]
    #[ignore = "requires a qualified local LiteRT profile"]
    fn english_live_changes_cite_the_correction() {
        let root = PathBuf::from(std::env::var_os("SONAFOLIO_TEST_LITERT").unwrap());
        let a = installed(&root).unwrap();
        let rows = [
            (1100, "We initially proposed a June launch."),
            (4300, "The new launch date is confirmed for July."),
        ]
        .map(|(at_ms, text)| TranscriptLine {
            at_ms,
            speaker: String::new(),
            text: text.into(),
            marker: false,
        });
        let answer = run_live(
            Some(&root),
            live::Request {
                transcript: &rows,
                prior: &[],
                question: Some("What is the final launch date?"),
                language: Some("English"),
                model: &a.model,
                sha256: Some(a.sha256),
                context: 8192,
            },
            &SummaryRuntime::new("no-fallback"),
            Arc::default(),
            false,
        )
        .unwrap();
        assert!(
            answer
                .items
                .iter()
                .any(|i| i.at_ms == Some(4300) && i.text.contains("July")),
            "{:?}",
            answer.items
        );
    }

    #[test]
    #[ignore = "requires a qualified local LiteRT profile"]
    fn shorthand_is_grounded_in_the_transcript() {
        let root = PathBuf::from(std::env::var_os("SONAFOLIO_TEST_LITERT").unwrap());
        let a = installed(&root).expect("missing qualified profile");
        let rows = [
            (1000, "Léa : Pour Tealium, on avait proposé juin."),
            (2700, "Maxime : Décision finale, Tealium passe en juillet."),
            (4100, "Maxime : Je transmets le devis SOLEAD vendredi."),
            (
                8200,
                "Léa : Le budget reste à valider. Personne n'a été désigné.",
            ),
        ]
        .map(|(at_ms, text)| TranscriptLine {
            at_ms,
            speaker: text.split_once(" : ").unwrap().0.to_owned(),
            text: text.split_once(" : ").unwrap().1.to_owned(),
            marker: false,
        });
        let request = live::Request {
            transcript: &rows,
            prior: &[],
            question: Some("devis SOLEAD ?"),
            language: Some("French"),
            model: &a.model,
            sha256: Some(a.sha256),
            context: a.context,
        };
        let result = run_live(
            Some(&root),
            request,
            &SummaryRuntime::new("no-fallback"),
            Arc::default(),
            true,
        )
        .unwrap();
        assert_eq!(result.items.len(), 1, "{:?}", result.items);
        println!("{:?}", result.items);
        assert!(result.items.iter().any(|i| i.at_ms == Some(4100)
            && i.text.contains("Maxime")
            && i.text.contains("SOLEAD")
            && i.text.to_lowercase().contains("vendredi")));
    }

    #[test]
    #[ignore = "requires a qualified local LiteRT profile"]
    fn benchmark_long_manual_recap_preserves_the_final_launch_date() {
        use crate::recap::*;
        let root = PathBuf::from(std::env::var_os("SONAFOLIO_TEST_LITERT").unwrap());
        let a = installed(&root).unwrap();
        let session = tempfile::tempdir().unwrap();
        let dir = session.path();
        std::fs::write(dir.join("session.json"),r#"{"schemaVersion":4,"id":"long","activeVersion":"v1","endedAtUtc":"2026-12-01T11:00:00Z"}"#).unwrap();
        let rows = (0..300).map(|i| {
            let text = match i {
                0 => "We initially proposed a June launch for Tealium.".to_owned(),
                151 => "Maxime accepted the task of sending the SOLEAD quote by Friday.".to_owned(),
                299 => "Final decision. We are moving the Tealium launch from June to July. The budget has no owner yet.".to_owned(),
                _ => format!("Item {i}. The warehouse team reviewed packaging materials and inventory levels. No decision was made."),
            };
            serde_json::json!({"seq":i,"kind":"segment","source":"Remote","startMs":i*10000,"endMs": i*10000+5000,"text":text}).to_string()
        }).collect::<Vec<_>>().join("\n");
        std::fs::write(dir.join("transcript.jsonl"), rows).unwrap();
        let book = sonafolio_notebook::Notebook::open(dir).unwrap();
        let now = Instant::now();
        let result = routed_recap(
            None,
            DraftRequest {
                session_dir: dir,
                notebook: &book,
                requested_language: Some("English"),
                model_path: &a.model,
                model_sha256: Some(a.sha256),
                model_context: a.context,
                template: RecapTemplate::Default,
                previous_structure: &[],
            },
            &a.runtime,
            Arc::default(),
            |_| {},
            false,
        )
        .unwrap();
        println!(
            "{} rows in {:?}, {}",
            result.included,
            now.elapsed(),
            result.text
        );
        assert_eq!(result.included, 300);
        assert!(!result.excerpted);
        assert!(!has_automatic_draft(dir, &book.active_version).unwrap());
        assert!(result.text.contains("July"));
    }

    #[test]
    #[ignore = "requires a qualified local LiteRT profile"]
    fn benchmark_french_recap_preserves_the_final_date_and_pending_budget() {
        use crate::recap::*;
        let root = PathBuf::from(std::env::var_os("SONAFOLIO_TEST_LITERT").unwrap());
        let a = installed(&root).unwrap();
        assert!(a.context >= 8192, "This profile only supports live tasks");
        let session = tempfile::tempdir().unwrap();
        let dir = session.path();
        std::fs::write(dir.join("session.json"),r#"{"schemaVersion":4,"id":"recap","activeVersion":"v1","endedAtUtc":"2026-12-01T10:00:20Z"}"#).unwrap();
        std::fs::write(dir.join("transcript.jsonl"),r#"{"seq":1,"kind":"segment","source":"Local","startMs":1000,"endMs":1800,"text":"Pour Tealium, on avait proposé juin."}
{"seq":2,"kind":"segment","source":"Remote","startMs":2000,"endMs":3900,"text":"Décision finale, Tealium passe en juillet. Maxime enverra le devis SOLEAD vendredi."}
{"seq":3,"kind":"segment","source":"Local","startMs":4000,"endMs":4900,"text":"Le budget reste à valider. Personne n’a été désigné."}"#).unwrap();
        let book = sonafolio_notebook::Notebook::open(dir).unwrap();
        let result = automatic_recap(
            None,
            DraftRequest {
                session_dir: dir,
                notebook: &book,
                requested_language: Some("French"),
                model_path: &a.model,
                model_sha256: Some(a.sha256),
                model_context: a.context,
                template: RecapTemplate::Default,
                previous_structure: &[],
            },
            &a.runtime,
            Arc::default(),
        )
        .unwrap();
        assert_eq!(result.backend, a.runtime.expected_backend.unwrap());
        println!("{}", result.text);
        for term in ["Tealium", "juillet", "SOLEAD", "vendredi", "budget"] {
            assert!(result.text.contains(term), "{term}");
        }
        assert!(
            result.text.contains("à valider")
                || result.text.contains("en attente")
                || result.text.contains("pas encore")
                || result.text.contains("reste")
        );
    }
}
