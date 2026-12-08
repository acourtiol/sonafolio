use crate::{Runtime, SpeakerSpan, check_cancelled, profiles::cosine, stop_helper};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    Cpu,
    CoreMl,
    Cuda,
}

impl Backend {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "cpu" => Some(Self::Cpu),
            "coreml" => Some(Self::CoreMl),
            "cuda" => Some(Self::Cuda),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::CoreMl => "coreml",
            Self::Cuda => "cuda",
        }
    }

    pub const fn execution_provider(self) -> &'static str {
        match self {
            Self::Cpu => "CPUExecutionProvider",
            Self::CoreMl => "CoreMLExecutionProvider",
            Self::Cuda => "CUDAExecutionProvider",
        }
    }

    pub fn runtime_library(self, root: &Path) -> PathBuf {
        match self {
            Self::Cpu | Self::CoreMl => Runtime::native_library(root),
            Self::Cuda => Runtime::native_library(&root.join("accelerators/cuda")),
        }
    }

    pub fn available(self, root: &Path) -> bool {
        let supported = match self {
            Self::Cpu => true,
            Self::CoreMl => cfg!(all(target_os = "macos", target_arch = "aarch64")),
            Self::Cuda => cfg!(all(target_os = "linux", target_arch = "x86_64")),
        };
        supported && self.runtime_library(root).is_file()
    }

    pub fn apply(self, command: &mut Command) {
        command.env("SONAFOLIO_SHERPA_BACKEND", self.name());
    }

    pub(crate) fn qualified(root: &Path, workload: Workload) -> Self {
        let path = root.join(workload.selection_file());
        let value = std::fs::metadata(&path)
            .ok()
            .filter(|file| file.is_file() && file.len() <= 16)
            .and_then(|_| std::fs::read_to_string(path).ok());
        value
            .and_then(|name| Self::from_name(name.trim()))
            .filter(|backend| backend.available(root))
            .unwrap_or(Self::Cpu)
    }
}

#[derive(Clone, Copy)]
pub enum Workload {
    Voice,
    Diarization,
}

impl Workload {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Voice => "voice",
            Self::Diarization => "diarization",
        }
    }

    const fn selection_file(self) -> &'static str {
        match self {
            Self::Voice => "voice-backend.txt",
            Self::Diarization => "diarization-backend.txt",
        }
    }
}

#[doc(hidden)]
#[derive(Deserialize, Serialize)]
pub struct ProbeComparison {
    pub elapsed_micros: u64,
    pub embeddings: Vec<Vec<f32>>,
    pub spans: Vec<SpeakerSpan>,
}

fn qualifies_accelerator(
    workload: Workload,
    cpu: &ProbeComparison,
    accelerator: &ProbeComparison,
) -> bool {
    // Keep a worst-case bound on the latency cost of moving work off the
    // CPU. Live voice proposals also need to keep up with incoming windows.
    let budget = match workload {
        Workload::Voice => 300_000,
        Workload::Diarization => cpu.elapsed_micros.saturating_mul(2),
    };
    !cpu.embeddings.is_empty()
        && cpu.embeddings.len() == accelerator.embeddings.len()
        && cpu
            .embeddings
            .iter()
            .zip(&accelerator.embeddings)
            .all(|(expected, actual)| cosine(expected, actual) >= 0.995)
        && cpu.spans == accelerator.spans
        && accelerator.elapsed_micros > 0
        && accelerator.elapsed_micros <= budget
}

/// Qualify execution on the user's actual device with a public fixture. Run each trial in a
/// separate process because native providers can abort on a hardware or model incompatibility.
pub fn qualify_backend(
    helper: &Path,
    root: &Path,
    fixture: &Path,
    workload: Workload,
    cancelled: &AtomicBool,
) -> io::Result<Backend> {
    let candidates: Vec<_> = [Backend::CoreMl, Backend::Cuda]
        .into_iter()
        .filter(|backend| backend.available(root))
        .collect();
    let mut selected = Backend::Cpu;
    if !candidates.is_empty()
        && let Some(cpu) = comparison(helper, root, fixture, workload, Backend::Cpu, cancelled)?
    {
        for backend in candidates {
            if run_probe(
                probe_command(helper, root, fixture, workload, backend, "--probe-provider"),
                cancelled,
            )? && let Some(measured) =
                comparison(helper, root, fixture, workload, backend, cancelled)?
                && qualifies_accelerator(workload, &cpu, &measured)
            {
                selected = backend;
                break;
            }
        }
    }
    check_cancelled(cancelled)?;
    let mut selection = tempfile::NamedTempFile::new_in(root)?;
    use std::io::Write as _;
    selection.write_all(selected.name().as_bytes())?;
    selection
        .persist(root.join(workload.selection_file()))
        .map_err(|error| error.error)?;
    Ok(selected)
}

fn comparison(
    helper: &Path,
    root: &Path,
    fixture: &Path,
    workload: Workload,
    backend: Backend,
    cancelled: &AtomicBool,
) -> io::Result<Option<ProbeComparison>> {
    let report = tempfile::NamedTempFile::new()?;
    let mut command = probe_command(
        helper,
        root,
        fixture,
        workload,
        backend,
        "--probe-comparison",
    );
    command.stdout(report.reopen()?);
    if !run_probe(command, cancelled)? || report.as_file().metadata()?.len() > 64 * 1024 {
        return Ok(None);
    }
    Ok(serde_json::from_slice(&fs::read(report.path())?).ok())
}

fn probe_command(
    helper: &Path,
    root: &Path,
    fixture: &Path,
    workload: Workload,
    backend: Backend,
    operation: &str,
) -> Command {
    let mut command = Command::new(helper);
    command
        .arg(operation)
        .arg(root)
        .arg(fixture)
        .arg(workload.name())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    backend.apply(&mut command);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

fn run_probe(mut command: Command, cancelled: &AtomicBool) -> io::Result<bool> {
    check_cancelled(cancelled)?;
    let mut child = command.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Err(error) = check_cancelled(cancelled) {
            stop_helper(&mut child);
            return Err(error);
        }
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                stop_helper(&mut child);
                return Ok(false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(elapsed_micros: u64) -> ProbeComparison {
        ProbeComparison {
            elapsed_micros,
            embeddings: vec![vec![1.0, 0.0], vec![0.0, 1.0]],
            spans: vec![SpeakerSpan {
                start_ms: 0,
                end_ms: 500,
                cluster: 0,
            }],
        }
    }

    #[test]
    fn a_slower_speaker_provider_qualifies_with_parity_and_within_budget() {
        let cpu = probe(138_789);
        let mut accelerator = probe(211_776);
        assert!(qualifies_accelerator(
            Workload::Diarization,
            &cpu,
            &accelerator
        ));
        assert!(qualifies_accelerator(Workload::Voice, &cpu, &accelerator));
        assert!(!qualifies_accelerator(
            Workload::Diarization,
            &cpu,
            &probe(280_000)
        ));
        assert!(!qualifies_accelerator(
            Workload::Voice,
            &cpu,
            &probe(300_001)
        ));
        accelerator.embeddings[1] = vec![1.0, 0.0];
        assert!(!qualifies_accelerator(Workload::Voice, &cpu, &accelerator));
        accelerator = probe(211_776);
        accelerator.spans[0].end_ms = 250;
        assert!(!qualifies_accelerator(
            Workload::Diarization,
            &cpu,
            &accelerator
        ));
    }
}
