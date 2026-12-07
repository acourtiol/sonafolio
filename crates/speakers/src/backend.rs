use crate::{Runtime, check_cancelled, stop_helper};
use std::{
    io,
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

/// Qualify execution on the user's actual device with a public fixture. Run each trial in a
/// separate process because native providers can abort on a hardware or model incompatibility.
pub fn qualify_backend(
    helper: &Path,
    root: &Path,
    fixture: &Path,
    workload: Workload,
    cancelled: &AtomicBool,
) -> io::Result<Backend> {
    // Core ML can delegate to the Apple Neural Engine or the GPU. CUDA is GPU-only.
    for backend in [Backend::CoreMl, Backend::Cuda] {
        check_cancelled(cancelled)?;
        if !backend.available(root) {
            continue;
        }
        let mut command = Command::new(helper);
        command
            .arg("--probe-provider")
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
        let mut child = command.spawn()?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Err(error) = check_cancelled(cancelled) {
                stop_helper(&mut child);
                return Err(error);
            }
            match child.try_wait() {
                Ok(Some(status)) if status.success() => {
                    let path = root.join(workload.selection_file());
                    std::fs::write(path, backend.name())?;
                    return Ok(backend);
                }
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                _ => {
                    stop_helper(&mut child);
                    break;
                }
            }
        }
    }
    Ok(Backend::Cpu)
}
