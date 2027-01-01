use crate::{SummaryError, SummaryRuntime, calibration::Observation};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const MAX_TRANSCRIPT_OUTPUT: u64 = 512 * 1024;

#[path = "inference_server.rs"]
pub(crate) mod inference_server;

#[derive(Clone, Copy)]
pub(super) struct Prompt<'a> {
    pub model: &'a Path,
    pub text: &'a str,
    pub context: usize,
    pub output_tokens: usize,
    pub temperature: Option<f32>,
    pub preview: Option<PreviewMarkers<'a>>,
}

#[derive(Clone, Copy)]
pub(super) struct PreviewMarkers<'a> {
    pub start: Option<&'a str>,
    pub end: &'a str,
}

pub(super) struct InferenceOutput {
    pub transcript: String,
    pub backend: &'static str,
    /// The local server explicitly reported a natural end, independently of any text markers.
    pub local_natural_stop: bool,
}

pub(super) fn model_file(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

pub(super) enum Progress<'a> {
    Preview(&'a str),
    SwitchingEngine,
}

pub(super) struct Job {
    pub(super) runtime: SummaryRuntime,
    server: Option<inference_server::ServerSession>,
    generation_fallback_used: bool,
}

impl Job {
    pub(super) fn new(runtime: &SummaryRuntime) -> Self {
        Self {
            runtime: runtime.clone(),
            server: None,
            generation_fallback_used: false,
        }
    }

    pub(super) fn run(
        &mut self,
        prompt: Prompt<'_>,
        cancelled: &AtomicBool,
        started: Instant,
        mut progress: impl FnMut(Progress<'_>),
    ) -> Result<InferenceOutput, SummaryError> {
        loop {
            let result = if self
                .runtime
                .executable
                .file_stem()
                .is_some_and(|stem| stem.eq_ignore_ascii_case("llama-server"))
            {
                inference_server::run(
                    &self.runtime,
                    prompt,
                    cancelled,
                    started,
                    |text| progress(Progress::Preview(text)),
                    None,
                    &mut self.server,
                )
            } else {
                self.server.take();
                run_observed(
                    &self.runtime,
                    prompt,
                    cancelled,
                    started,
                    |text| progress(Progress::Preview(text)),
                    None,
                )
            };
            if matches!(
                result,
                Err(SummaryError::Startup(_)
                    | SummaryError::Generation(_)
                    | SummaryError::Deadline)
            ) {
                crate::litert::record_failure(self.runtime.expected_backend);
            }
            // Once a request has run, subsequent prompts in the job keep its engine.
            let startup_failure = matches!(&result, Err(SummaryError::Startup(_)));
            let generation_failure = matches!(&result, Err(SummaryError::Generation(_)));
            let retry_generation = generation_failure && !self.generation_fallback_used;
            if self.generation_fallback_used || (!startup_failure && !retry_generation) {
                return result;
            }
            let Some(fallback) = self.runtime.startup_fallbacks.pop_front() else {
                return result;
            };
            crate::check(cancelled, started, self.runtime.job_timeout)?;
            self.server.take();
            if generation_failure {
                self.generation_fallback_used = true;
            }
            self.runtime.executable = fallback.executable;
            self.runtime.gpu_layers = fallback.gpu_layers;
            self.runtime.expected_backend = fallback.expected_backend;
            progress(Progress::SwitchingEngine);
        }
    }
}

pub(super) fn startup_error(error: io::Error) -> SummaryError {
    SummaryError::Startup(format!("Could not start the local assistant: {error}"))
}

pub(super) fn run_observed(
    runtime: &SummaryRuntime,
    prompt: Prompt<'_>,
    cancelled: &AtomicBool,
    started: Instant,
    mut on_preview: impl FnMut(&str),
    mut observation: Option<&mut Observation>,
) -> Result<InferenceOutput, SummaryError> {
    if runtime
        .executable
        .file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("llama-server"))
    {
        let mut server = None;
        return inference_server::run(
            runtime,
            prompt,
            cancelled,
            started,
            on_preview,
            observation,
            &mut server,
        );
    }
    crate::check(cancelled, started, runtime.job_timeout)?;
    if let Some(backend) = runtime
        .expected_backend
        .filter(|b| b.starts_with("fastflowlm-"))
    {
        use sonafolio_speech::managed_runtime::fastflowlm::assistant::{Request, generate};
        if prompt.context > crate::litert::capacity(backend).unwrap_or_default() as usize {
            return Err(SummaryError::Invalid(
                "Unsupported AMD model context.".into(),
            ));
        }
        let now = Instant::now();
        let deadline = (now + runtime.attempt_timeout).min(started + runtime.job_timeout);
        let result = generate(
            Request {
                executable: &runtime.executable,
                weights: prompt.model,
                system: crate::writing::SYSTEM,
                prompt: prompt.text,
                context: prompt.context,
                output: prompt.output_tokens,
                temperature: prompt.temperature.unwrap_or(0.0),
            },
            cancelled,
            deadline,
        );
        if let Some(obs) = observation {
            obs.finish(now, "");
        }
        crate::check(cancelled, started, runtime.job_timeout)?;
        let transcript = result.map_err(startup_error)?;
        return Ok(InferenceOutput {
            transcript,
            backend,
            local_natural_stop: false,
        });
    }
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("prompt.txt");
    let output_path = dir.path().join("output.txt");
    let stderr_path = dir.path().join("stderr.txt");
    let stdout_path = dir.path().join("stdout.txt");
    fs::write(&input, prompt.text)?;
    // Older CLI executables can echo parts of the prompt. Only preview their
    // output when a standalone start marker separates it from those echoes.
    let preview = prompt.preview.filter(|markers| markers.start.is_some());
    let stdout = if preview.is_some() {
        Stdio::from(File::create(&stdout_path)?)
    } else {
        Stdio::null()
    };
    let mut command = Command::new(&runtime.executable);
    let litert = runtime
        .expected_backend
        .filter(|b| b.starts_with("litert-"));
    if let Some(backend) = litert {
        let capacity = crate::litert::capacity(backend)
            .ok_or_else(|| SummaryError::Invalid("Unknown LiteRT accelerator.".into()))?
            as usize;
        if prompt.context > capacity || prompt.model.extension().is_none_or(|ext| ext != "litertlm")
        {
            return Err(SummaryError::Invalid(
                "The model or context does not fit this accelerator.".into(),
            ));
        }
        command
            .args(["-I", "-c", include_str!("litert.py")])
            .arg(prompt.model)
            .arg(&input)
            .arg(crate::writing::SYSTEM)
            .arg(&output_path)
            .arg(capacity.to_string())
            .arg(prompt.output_tokens.to_string())
            .arg(prompt.temperature.unwrap_or(0.0).to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    } else {
        command
            .arg("-m")
            .arg(prompt.model)
            .arg("-f")
            .arg(&input)
            .arg("--system-prompt")
            .arg(crate::writing::SYSTEM)
            .arg("-c")
            .arg(prompt.context.to_string())
            .arg("-n")
            .arg(prompt.output_tokens.to_string())
            .arg("-o")
            .arg(&output_path)
            .args([
                "--simple-io",
                "--no-display-prompt",
                "-st",
                "-rea",
                "off",
                "--offline",
            ])
            .env_remove("LLAMA_ARG_SERVER_BASE")
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(Stdio::from(File::create(&stderr_path)?));
        if let Some(layers) = runtime.gpu_layers {
            command.arg("-ngl").arg(layers.to_string());
        }
        if let Some(temperature) = prompt.temperature {
            command.arg("--temp").arg(temperature.to_string());
        }
    }
    prepare_command(&mut command);
    let mut child = command.spawn().map_err(startup_error)?;
    #[cfg(windows)]
    let _job = attach_job(&child);

    let attempt_started = Instant::now();
    let mut previous_preview = String::new();
    let mut recent_size = 0;
    let status = loop {
        if cancelled.load(Ordering::Relaxed) {
            stop(&mut child);
            return Err(SummaryError::Cancelled);
        }
        if started.elapsed() > runtime.job_timeout {
            stop(&mut child);
            return Err(SummaryError::Deadline);
        }
        if attempt_started.elapsed() > runtime.attempt_timeout {
            stop(&mut child);
            return Err(SummaryError::Generation(
                "The local model took too long to respond.".into(),
            ));
        }
        if let Some(observation) = observation.as_deref_mut() {
            observation.memory(&child);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                stop(&mut child);
                return Err(error.into());
            }
        }
        if let Some(markers) = &preview {
            let size = fs::metadata(&stdout_path).map_or(0, |metadata| metadata.len());
            if size > recent_size && size <= MAX_TRANSCRIPT_OUTPUT {
                recent_size = size;
                if let Ok(bytes) = fs::read(&stdout_path) {
                    let clean = without_terminal_escapes(&String::from_utf8_lossy(&bytes));
                    if let Some(text) = preview_text(&clean, markers)
                        && text != previous_preview
                    {
                        on_preview(text);
                        previous_preview = text.to_owned();
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let diagnostic = read_tail(&stderr_path, 64 * 1024).unwrap_or_default();
    if let Some(observation) = observation {
        observation.finish(attempt_started, &diagnostic);
    }
    if litert.is_some() && !status.success() {
        return Err(SummaryError::Startup(
            "The local accelerator could not process this request.".into(),
        ));
    }
    if !status.success() {
        let diagnostic: String = diagnostic
            .chars()
            .rev()
            .take(2000)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        return Err(SummaryError::Generation(if diagnostic.trim().is_empty() {
            format!("The local assistant exited with {status}.")
        } else {
            format!(
                "The local assistant exited with {status}. {}",
                diagnostic.trim()
            )
        }));
    }
    if fs::metadata(&output_path)?.len() > MAX_TRANSCRIPT_OUTPUT {
        return Err(SummaryError::Generation(
            "The local model returned too much output.".into(),
        ));
    }
    let raw = fs::read_to_string(output_path)?;
    Ok(InferenceOutput {
        transcript: raw.trim().to_owned(),
        backend: litert.unwrap_or_else(|| observed_backend(runtime, &diagnostic)),
        local_natural_stop: false,
    })
}

fn preview_text<'a>(text: &'a str, markers: &PreviewMarkers<'_>) -> Option<&'a str> {
    let value = if let Some(start) = markers.start {
        text.split_once(&format!("\n{start}\n"))
            .map(|(_, value)| value)
            .or_else(|| text.strip_prefix(start)?.strip_prefix('\n'))?
    } else {
        text
    };
    let mut value = value
        .split_once(markers.end)
        .map_or(value, |(value, _)| value)
        .trim_end();
    if let Some(prefix) = markers
        .end
        .char_indices()
        .rev()
        .filter_map(|(index, _)| (index > 0).then_some(&markers.end[..index]))
        .find(|prefix| value.ends_with(prefix))
    {
        value = value.strip_suffix(prefix).unwrap_or(value);
    }
    let value = value
        .split_once("\nExiting...")
        .map_or(value, |(value, _)| value)
        .trim();
    (!value.is_empty()).then_some(value)
}

fn without_terminal_escapes(raw: &str) -> String {
    let mut clean = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        } else if c == '\n' || c == '\t' || !c.is_control() {
            clean.push(c);
        }
    }
    clean
}

fn read_tail(path: &Path, max: u64) -> io::Result<String> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(file.metadata()?.len().saturating_sub(max)))?;
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn observed_backend(runtime: &SummaryRuntime, diagnostic: &str) -> &'static str {
    if runtime.gpu_layers == Some(0) || diagnostic.contains("offloaded 0/") {
        return "cpu";
    }
    for line in diagnostic
        .lines()
        .map(str::trim)
        .filter(|line| line.contains("using device"))
    {
        let line = line.to_ascii_lowercase();
        if line.contains("rocm") || line.contains("hip") {
            return "rocm";
        }
        if line.contains("using device htp0") {
            return "hexagon";
        }
        if line.contains("opencl") {
            return "opencl";
        }
        if line.contains("vulkan") {
            return "vulkan";
        }
        if line.contains("cuda") {
            return "cuda";
        }
        if line.contains("metal") || line.contains("mtl") {
            return "metal";
        }
    }
    "unknown"
}

pub(crate) fn prepare_command(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW.0);
    }
}

fn stop(child: &mut Child) {
    #[cfg(unix)]
    if let Ok(group) = i32::try_from(child.id()) {
        // The unreaped child owns a separate group created before exec.
        unsafe { libc::kill(-group, libc::SIGKILL) };
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
fn attach_job(child: &Child) -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
    };

    // The job owns the runtime's child processes until inference ends.
    let handle = unsafe { CreateJobObjectW(None, None) }.ok()?;
    let job = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
        .ok()?;
        AssignProcessToJobObject(handle, HANDLE(child.as_raw_handle())).ok()?;
    }
    Some(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapdragon_device_selection_requires_actual_offload() {
        let runtime = SummaryRuntime::new("llama-server.exe");
        for (device, backend) in [("HTP0:0", "hexagon"), ("OpenCL", "opencl")] {
            let log = format!("load_model: using device {device} (Qualcomm)");
            assert_eq!(observed_backend(&runtime, &log), backend);
            assert_eq!(
                observed_backend(&runtime, &format!("{log}\noffloaded 0/24 layers")),
                "cpu"
            );
        }
    }

    fn synthetic_prompt(model: &Path) -> Prompt<'_> {
        Prompt {
            model,
            text: "Synthetic prompt",
            context: 2048,
            output_tokens: 32,
            temperature: None,
            preview: None,
        }
    }

    #[test]
    fn tries_registered_startup_fallbacks_in_order_and_keeps_cancellation_terminal() {
        let fixture = tempfile::tempdir().unwrap();
        let primary = fixture.path().join("llama-server");
        let fallback = fixture.path().join("other-llama");
        let cpu = fixture.path().join("cpu-llama");
        let runtime = SummaryRuntime::new(&primary)
            .with_startup_fallback(SummaryRuntime::new(&fallback))
            .with_startup_fallback(SummaryRuntime::new(&cpu));
        let mut job = Job::new(&runtime);
        let prompt = synthetic_prompt(fixture.path());
        let cancelled = AtomicBool::new(true);
        let result = job.run(prompt, &cancelled, Instant::now(), |_| {
            panic!("a cancelled attempt must never schedule recovery");
        });
        assert!(matches!(result, Err(SummaryError::Cancelled)));
        assert_eq!(job.runtime.executable, primary);

        cancelled.store(false, Ordering::Relaxed);
        let mut switches = 0;
        let mut job = Job::new(&runtime);
        let result = job.run(prompt, &cancelled, Instant::now(), |event| {
            if matches!(event, Progress::SwitchingEngine) {
                switches += 1;
            }
        });
        assert!(matches!(result, Err(SummaryError::Startup(_))));
        assert_eq!(job.runtime.executable, cpu);
        assert_eq!(switches, 2);
        assert!(job.runtime.startup_fallbacks.is_empty());
    }

    #[cfg(unix)]
    fn executable(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn switches_after_a_server_exits_during_startup_and_keeps_the_engine_for_later_prompts() {
        let fixture = tempfile::tempdir().unwrap();
        let primary = executable(
            fixture.path(),
            "llama-server",
            "echo 'Simulated GPU initialization failure' >&2\nexit 1\n",
        );
        let fallback = executable(
            fixture.path(),
            "other-llama",
            r#"while [ "$#" -gt 0 ]; do
    if [ "$1" = "-o" ]; then
        printf 'Generated on the fallback\n' > "$2"
        exit
    fi
    shift
done
exit 1
"#,
        );
        let mut alternate = SummaryRuntime::new(&fallback);
        alternate.gpu_layers = Some(0);
        let runtime = SummaryRuntime::new(primary).with_startup_fallback(alternate);
        let mut job = Job::new(&runtime);
        let prompt = synthetic_prompt(fixture.path());
        let started = Instant::now();
        let cancelled = AtomicBool::new(false);
        let mut switches = 0;
        for _ in 0..2 {
            let result = job
                .run(prompt, &cancelled, started, |event| {
                    if matches!(event, Progress::SwitchingEngine) {
                        switches += 1;
                    }
                })
                .unwrap();
            assert_eq!(result.transcript, "Generated on the fallback");
            assert_eq!(result.backend, "cpu");
        }
        assert_eq!(switches, 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_generation_failure_retries_once_on_the_next_engine() {
        let fixture = tempfile::tempdir().unwrap();
        let primary = executable(
            fixture.path(),
            "llama-cli",
            r#"count_file="$(dirname "$0")/primary-count"
count=$(cat "$count_file" 2>/dev/null || echo 0)
count=$((count + 1))
echo "$count" > "$count_file"
while [ "$#" -gt 0 ]; do
    if [ "$1" = "-o" ]; then
        if [ "$count" -eq 1 ]; then
            printf 'Primary complete\n' > "$2"
            exit 0
        fi
        printf 'Partial output that must not leak\n' > "$2"
        exit 1
    fi
    shift
done
exit 1
"#,
        );
        let fallback = executable(
            fixture.path(),
            "other-llama",
            r#"while [ "$#" -gt 0 ]; do
    if [ "$1" = "-o" ]; then
        printf 'Generated on fallback\n' > "$2"
        exit 0
    fi
    shift
done
exit 1
"#,
        );
        let mut alternate = SummaryRuntime::new(&fallback);
        alternate.gpu_layers = Some(0);
        let runtime = SummaryRuntime::new(&primary).with_startup_fallback(alternate);
        let mut job = Job::new(&runtime);
        let prompt = Prompt {
            preview: Some(PreviewMarkers {
                start: Some("ANSWER"),
                end: "DONE",
            }),
            ..synthetic_prompt(fixture.path())
        };
        let mut switches = 0;
        let first = job
            .run(prompt, &AtomicBool::new(false), Instant::now(), |_| {})
            .unwrap();
        assert_eq!(first.transcript, "Primary complete");
        let result = job.run(prompt, &AtomicBool::new(false), Instant::now(), |event| {
            if matches!(event, Progress::SwitchingEngine) {
                switches += 1;
            }
        });
        let result = result.unwrap();
        assert_eq!(result.transcript, "Generated on fallback");
        assert!(
            !result
                .transcript
                .contains("Partial output that must not leak")
        );
        assert_eq!(job.runtime.executable, fallback);
        assert_eq!(switches, 1);
    }

    #[cfg(unix)]
    #[test]
    fn generation_recovery_does_not_chain_through_another_engine() {
        let fixture = tempfile::tempdir().unwrap();
        let primary = executable(
            fixture.path(),
            "llama-cli",
            "echo 'primary failure' >&2\nexit 1\n",
        );
        let first = executable(
            fixture.path(),
            "first-fallback",
            "echo 'fallback failure' >&2\nexit 1\n",
        );
        let second = executable(
            fixture.path(),
            "second-fallback",
            "while [ \"$#\" -gt 0 ]; do if [ \"$1\" = '-o' ]; then echo unexpected > \"$2\"; exit 0; fi; shift; done\n",
        );
        let runtime = SummaryRuntime::new(primary)
            .with_startup_fallback(SummaryRuntime::new(first.clone()))
            .with_startup_fallback(SummaryRuntime::new(second));
        let mut job = Job::new(&runtime);
        let mut switches = 0;
        let result = job.run(
            synthetic_prompt(fixture.path()),
            &AtomicBool::new(false),
            Instant::now(),
            |event| {
                if matches!(event, Progress::SwitchingEngine) {
                    switches += 1;
                }
            },
        );
        assert!(matches!(result, Err(SummaryError::Generation(_))));
        assert_eq!(job.runtime.executable, first);
        assert_eq!(switches, 1);
    }

    #[test]
    fn previews_only_an_answer_after_a_standalone_marker() {
        let markers = PreviewMarkers {
            start: Some("ANSWER"),
            end: "DONE",
        };
        let echo = without_terminal_escapes("\n> Instructions say print ANSWER first.\n\u{1b}[0m");
        assert_eq!(preview_text(&echo, &markers), None);
        let draft =
            format!("{echo}\nANSWER\n\u{1b}[34mA quoted passage\u{1b}[0m\nDONE\nExiting...");
        let draft = without_terminal_escapes(&draft);
        assert_eq!(preview_text(&draft, &markers), Some("A quoted passage"));
    }

    #[test]
    fn summary_drafts_exclude_partial_and_complete_end_markers() {
        let markers = PreviewMarkers {
            start: None,
            end: crate::COMPLETE,
        };
        let content = "## Décision\n- La livraison aura lieu vendredi.";
        for count in 0..=markers.end.len() {
            let stream = format!("{content}\n{}", &markers.end[..count]);
            assert_eq!(preview_text(&stream, &markers), Some(content));
        }
    }

    #[test]
    #[cfg(unix)]
    fn cancellation_stops_the_engine_and_its_children() {
        use std::thread;

        let fixture = tempfile::tempdir().unwrap();
        // The child announces itself, then waits for a signal sent only after
        // cancellation. A slow test runner cannot let it finish before we cancel.
        let program = executable(
            fixture.path(),
            "fake-llama",
            r#"cd "${0%/*}" || exit 1
(
    : > engine-ready
    while [ -f engine-ready ] && [ ! -f check-child ]; do sleep 0.05; done
    : > engine-still-running
) &
wait
"#,
        );
        let cancelled = AtomicBool::new(false);
        let (ready, orphan) = (
            fixture.path().join("engine-ready"),
            fixture.path().join("engine-still-running"),
        );
        let runtime = SummaryRuntime::new(program);
        thread::scope(|scope| {
            let result = scope.spawn(|| {
                Job::new(&runtime).run(
                    synthetic_prompt(fixture.path()),
                    &cancelled,
                    Instant::now(),
                    |_| {},
                )
            });
            let deadline = Instant::now() + Duration::from_secs(15);
            while !ready.exists() && !result.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            cancelled.store(true, Ordering::Relaxed);
            let outcome = result.join().unwrap().map(|_| ());
            fs::write(fixture.path().join("check-child"), []).unwrap();
            assert!(
                ready.exists(),
                "Engine child never became ready: {outcome:?}"
            );
            assert!(matches!(outcome, Err(SummaryError::Cancelled)));
        });
        thread::sleep(Duration::from_millis(1100));
        assert!(!orphan.exists(), "An engine child survived cancellation");
    }
}
