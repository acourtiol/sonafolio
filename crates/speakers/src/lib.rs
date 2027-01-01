//! Runs local speaker analysis in an isolated helper process.

mod backend;
mod consolidation;
mod live_voice;
pub mod profiles;
pub mod qualification;
pub use backend::{Backend, ProbeComparison, Workload, qualify_backend};
pub use live_voice::{LiveVoiceStream, OnlineSpeakers};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env::{self, consts::EXE_SUFFIX},
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

const HELPER: &str = "sonafolio-speaker-helper";
const JOB_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const MAX_RESULT_BYTES: usize = 32 * 1024 * 1024;
const MAX_DIAGNOSTIC_BYTES: usize = 64 * 1024;
pub const SAMPLE_RATE: u32 = 16_000;
pub const EMBEDDING_METHOD: &str = "campplus-zh-en";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeRange {
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerSpan {
    pub start_ms: u64,
    pub end_ms: u64,
    pub cluster: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Analysis {
    pub spans: Vec<SpeakerSpan>,
    /// Time ranges where the segmentation runtime detected different voices at the same time.
    /// Older helpers never produced this evidence.
    #[serde(default)]
    pub detected_overlap: Option<Vec<TimeRange>>,
}

/// Return sorted and disjoint intervals containing more than one speaker.
pub fn overlapping_speech(spans: &[SpeakerSpan]) -> Vec<TimeRange> {
    let mut events = Vec::with_capacity(spans.len() * 2);
    for span in spans {
        if span.end_ms > span.start_ms {
            events.push((span.start_ms, true, span.cluster));
            events.push((span.end_ms, false, span.cluster));
        }
    }
    events.sort_unstable();
    let mut overlap: Vec<TimeRange> = Vec::new();
    let mut active = BTreeMap::<u32, usize>::new();
    let mut previous = 0;
    for (time, start, cluster) in events {
        if time > previous && active.len() > 1 {
            if let Some(last) = overlap.last_mut().filter(|last| last.end_ms == previous) {
                last.end_ms = time;
            } else {
                overlap.push(TimeRange {
                    start_ms: previous,
                    end_ms: time,
                });
            }
        }
        if start {
            *active.entry(cluster).or_default() += 1;
        } else if let Some(count) = active.get_mut(&cluster) {
            *count -= 1;
            if *count == 0 {
                active.remove(&cluster);
            }
        }
        previous = time;
    }
    overlap
}

fn speaker_command(helper: &Path, backend: Backend) -> Command {
    let mut command = Command::new(helper);
    // CPU speaker inference should yield to the call and other foreground work.
    #[cfg(unix)]
    if backend == Backend::Cpu && Path::new("/usr/bin/nice").is_file() {
        command = Command::new("/usr/bin/nice");
        command.args(["-n", "10", "--"]).arg(helper);
    }
    backend.apply(&mut command);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        let mut flags = CREATE_NO_WINDOW;
        if backend == Backend::Cpu {
            flags |= BELOW_NORMAL_PRIORITY_CLASS;
        }
        command.creation_flags(flags);
    }
    command
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "operation", rename_all = "camelCase")]
pub enum Job {
    Analyze {
        count: Option<u32>,
    },
    Embed {
        ranges: Vec<TimeRange>,
    },
    EmbedMany {
        samples: BTreeMap<String, Vec<TimeRange>>,
    },
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Request {
    pub runtime: PathBuf,
    pub audio: PathBuf,
    pub job: Job,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "camelCase")]
pub enum Response {
    Analysis(Analysis),
    Embedding { vector: Vec<f32> },
    Embeddings { vectors: BTreeMap<String, Vec<f32>> },
}

pub struct Runtime {
    pub library: PathBuf,
    pub segmentation: PathBuf,
    pub embedding: PathBuf,
}

impl Runtime {
    pub fn native_library(directory: &Path) -> PathBuf {
        let native_library = if cfg!(target_os = "windows") {
            "sherpa-onnx-c-api.dll"
        } else if cfg!(target_os = "macos") {
            "libsherpa-onnx-c-api.dylib"
        } else {
            "libsherpa-onnx-c-api.so"
        };
        #[cfg(target_os = "macos")]
        if let Some(frameworks) = macos_bundle_frameworks(directory) {
            return frameworks.join(native_library);
        }
        let local = directory.join("lib").join(native_library);
        #[cfg(target_os = "macos")]
        if !local.exists()
            && let Ok(exe) = env::current_exe()
            && let Some(macos) = exe.parent().filter(|dir| dir.ends_with("Contents/MacOS"))
            && let Some(contents) = macos.parent()
        {
            return contents.join("Frameworks").join(native_library);
        }
        local
    }

    pub fn from_directory(directory: &Path) -> io::Result<Self> {
        let library = Self::native_library(directory);
        let segmentation =
            directory.join("models/sherpa-onnx-pyannote-segmentation-3-0/model.onnx");
        let embedding =
            directory.join("models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx");
        for path in [&library, &segmentation, &embedding] {
            if !path.is_absolute() || !path.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "The local speaker runtime or its models are missing.",
                ));
            }
        }
        Ok(Self {
            library,
            segmentation,
            embedding,
        })
    }
}

type RuntimeLocator = fn() -> Option<PathBuf>;
static RUNTIME_LOCATOR: std::sync::OnceLock<RuntimeLocator> = std::sync::OnceLock::new();

/// Allow the desktop app to resolve a newly installed runtime without restarting.
pub fn set_runtime_locator(locator: RuntimeLocator) {
    let _ = RUNTIME_LOCATOR.set(locator);
}

/// Locate the helper installed alongside its native library and models.
pub fn managed_helper_path(runtime: &Path) -> PathBuf {
    runtime.join("bin").join(format!("{HELPER}{EXE_SUFFIX}"))
}

/// Locate the managed Sherpa runtime used for speaker identification.
pub fn local_helper_paths() -> io::Result<(PathBuf, PathBuf)> {
    let app = env::current_exe()?;
    let beside_app = app
        .parent()
        .ok_or_else(|| io::Error::other("Could not locate the app directory."))?;
    let runtime = env::var_os("SONAFOLIO_SPEAKER_RUNTIME")
        .map(PathBuf::from)
        .or_else(|| RUNTIME_LOCATOR.get().and_then(|locate| locate()))
        .unwrap_or_else(|| {
            #[cfg(target_os = "macos")]
            if let Some(resources) = macos_bundle_speaker_resources(beside_app)
                && resources.is_dir()
                && Runtime::native_library(&resources).is_file()
            {
                return resources;
            }
            beside_app.join("runtimes/speakers")
        });
    let helper = env::var_os("SONAFOLIO_SPEAKER_HELPER")
        .map(PathBuf::from)
        .or_else(|| {
            let path = managed_helper_path(&runtime);
            path.is_file().then_some(path)
        })
        .unwrap_or_else(|| beside_app.join(format!("{HELPER}{EXE_SUFFIX}")));
    check_helper(&helper)?;
    if !runtime.is_absolute() || !runtime.is_dir() || !Runtime::native_library(&runtime).is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "The local inference runtime is missing.",
        ));
    }
    Ok((helper, runtime))
}

#[cfg(any(target_os = "macos", test))]
const MACOS_SPEAKER_RESOURCES: &str = "Contents/Resources/runtimes/speakers";

#[cfg(any(target_os = "macos", test))]
fn macos_bundle_speaker_resources(executable_directory: &Path) -> Option<PathBuf> {
    if !executable_directory.ends_with("Contents/MacOS") {
        return None;
    }
    let app = executable_directory.parent()?.parent()?;
    Some(app.join(MACOS_SPEAKER_RESOURCES))
}

#[cfg(any(target_os = "macos", test))]
fn macos_bundle_frameworks(speaker_resources: &Path) -> Option<PathBuf> {
    if !speaker_resources.ends_with(MACOS_SPEAKER_RESOURCES) {
        return None;
    }
    let contents = speaker_resources.ancestors().nth(3)?;
    Some(contents.join("Frameworks"))
}

fn check_helper(helper: &Path) -> io::Result<()> {
    if !helper.is_absolute() || !helper.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "The local speaker helper is missing.",
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct LocalSpeakers {
    helper: PathBuf,
    runtime: PathBuf,
}

impl LocalSpeakers {
    pub fn discover() -> io::Result<Self> {
        let (helper, runtime) = local_helper_paths()?;
        Self::new(helper, runtime)
    }

    pub fn new(helper: PathBuf, runtime: PathBuf) -> io::Result<Self> {
        check_helper(&helper)?;
        Runtime::from_directory(&runtime)?;
        Ok(Self { helper, runtime })
    }

    pub fn embedding_model_sha256(&self) -> io::Result<String> {
        let path = Runtime::from_directory(&self.runtime)?.embedding;
        let mut file = File::open(path)?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 128 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                return Ok(hex::encode(hash.finalize()));
            }
            hash.update(&buffer[..count]);
        }
    }

    pub fn analyze(
        &self,
        audio: &Path,
        count: Option<u32>,
        cancelled: &AtomicBool,
        progress: impl FnMut(u8),
    ) -> io::Result<Analysis> {
        match self.run(audio, Job::Analyze { count }, cancelled, progress)? {
            Response::Analysis(mut analysis) => {
                if count.is_none()
                    && let Some(samples) = consolidation::samples(&analysis)
                {
                    match self.embed_many(audio, samples, cancelled) {
                        Ok(vectors) => consolidation::consolidate(&mut analysis, &vectors),
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                            return Err(error);
                        }
                        // A failed second pass must not discard the original detection.
                        Err(_) => {}
                    }
                }
                Ok(analysis)
            }
            _ => Err(invalid("Expected a speaker analysis result.")),
        }
    }

    pub fn embed(
        &self,
        audio: &Path,
        ranges: Vec<TimeRange>,
        cancelled: &AtomicBool,
    ) -> io::Result<Vec<f32>> {
        match self.run(audio, Job::Embed { ranges }, cancelled, |_| {})? {
            Response::Embedding { vector } => Ok(vector),
            _ => Err(invalid("Expected a voice embedding result.")),
        }
    }

    pub fn embed_many(
        &self,
        audio: &Path,
        samples: BTreeMap<String, Vec<TimeRange>>,
        cancelled: &AtomicBool,
    ) -> io::Result<BTreeMap<String, Vec<f32>>> {
        match self.run(audio, Job::EmbedMany { samples }, cancelled, |_| {})? {
            Response::Embeddings { vectors } => Ok(vectors),
            _ => Err(invalid("Expected voice embedding results.")),
        }
    }

    /// Start a supervised persistent CAM++ helper for optional live voice hints. The child is
    /// created lazily here, only after the recorder opts into the feature.
    pub fn live_voice_stream(
        &self,
        cancelled: std::sync::Arc<AtomicBool>,
    ) -> io::Result<LiveVoiceStream> {
        let backend = Backend::qualified(&self.runtime, Workload::Voice);
        match LiveVoiceStream::start_with_backend(
            &self.helper,
            &self.runtime,
            cancelled.clone(),
            backend,
        ) {
            Err(_) if backend != Backend::Cpu && !cancelled.load(Ordering::Acquire) => {
                LiveVoiceStream::start_with_backend(
                    &self.helper,
                    &self.runtime,
                    cancelled,
                    Backend::Cpu,
                )
            }
            result => result,
        }
    }

    fn run(
        &self,
        audio: &Path,
        job: Job,
        cancelled: &AtomicBool,
        mut progress: impl FnMut(u8),
    ) -> io::Result<Response> {
        let workload = match job {
            Job::Analyze { .. } => Workload::Diarization,
            _ => Workload::Voice,
        };
        let backend = Backend::qualified(&self.runtime, workload);
        let mut last = 0;
        let mut report = |value| {
            if value > last {
                last = value;
                progress(value);
            }
        };
        match self.run_once(audio, &job, cancelled, &mut report, backend) {
            Err(_) if backend != Backend::Cpu && !cancelled.load(Ordering::Acquire) => {
                self.run_once(audio, &job, cancelled, &mut report, Backend::Cpu)
            }
            result => result,
        }
    }

    fn run_once(
        &self,
        audio: &Path,
        job: &Job,
        cancelled: &AtomicBool,
        mut progress: impl FnMut(u8),
        backend: Backend,
    ) -> io::Result<Response> {
        check_cancelled(cancelled)?;
        let directory = tempfile::Builder::new()
            .prefix("sonafolio-speakers-")
            .tempdir()?;
        let request = Request {
            runtime: self.runtime.clone(),
            audio: audio.canonicalize()?,
            job: job.clone(),
        };
        serde_json::to_writer(File::create(directory.path().join("job.json"))?, &request)
            .map_err(io::Error::other)?;
        let diagnostics_path = directory.path().join("diagnostics.txt");
        let mut command = speaker_command(&self.helper, backend);
        command
            .arg("--job")
            .arg(directory.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(File::create(&diagnostics_path)?);
        let started = Instant::now();
        let mut helper = command.spawn()?;
        let output = helper
            .stdout
            .take()
            .expect("the speaker result uses a pipe");
        let output = thread::Builder::new()
            .name("sonafolio-speaker-result".into())
            .spawn(move || consume_bounded(output, MAX_RESULT_BYTES));
        let output = match output {
            Ok(output) => output,
            Err(error) => {
                stop_helper(&mut helper);
                return Err(error);
            }
        };
        let progress_path = directory.path().join("progress.txt");
        let mut last_reported = 0;
        let status = (|| {
            loop {
                check_cancelled(cancelled)?;
                if let Some(status) = helper.try_wait()? {
                    return Ok(status);
                }
                if started.elapsed() >= JOB_TIMEOUT {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Speaker analysis timed out.",
                    ));
                }
                if let Ok(value) = read_progress(&progress_path)
                    && value > last_reported
                {
                    progress(value);
                    last_reported = value;
                }
                thread::sleep(Duration::from_millis(100));
            }
        })();
        let status = match status {
            Ok(status) => status,
            Err(error) => {
                stop_helper(&mut helper);
                let _ = output.join();
                return Err(error);
            }
        };
        let result = output
            .join()
            .map_err(|_| io::Error::other("Could not read the speaker result."))?;
        check_cancelled(cancelled)?;
        if !status.success() {
            let detail = read_bounded(&diagnostics_path, MAX_DIAGNOSTIC_BYTES)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default();
            let relevant = detail
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(str::trim)
                .unwrap_or("Check the installed speaker runtime and retained audio.");
            return Err(io::Error::other(format!(
                "The local speaker helper stopped ({status}). {}",
                relevant.chars().take(360).collect::<String>()
            )));
        }
        let result = serde_json::from_slice(&result?).map_err(io::Error::other)?;
        progress(100);
        Ok(result)
    }
}

fn read_progress(path: &Path) -> io::Result<u8> {
    let bytes = read_bounded(path, 512)?;
    let completed = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .and_then(|last| std::str::from_utf8(&bytes[..last]).ok());
    Ok(completed
        .and_then(|values| values.lines().next_back()?.parse::<u8>().ok())
        .filter(|value| *value <= 100)
        .unwrap_or_default())
}

fn read_bounded(path: &Path, max: usize) -> io::Result<Vec<u8>> {
    consume_bounded(File::open(path)?, max)
}

fn consume_bounded(input: impl Read, max: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(invalid(
            "The speaker helper output exceeded its size limit.",
        ));
    }
    Ok(bytes)
}

fn stop_helper(helper: &mut std::process::Child) {
    let _ = helper.kill();
    let _ = helper.wait();
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Speaker analysis was cancelled.",
        ));
    }
    Ok(())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn only_cpu_speaker_inference_yields_to_the_call() {
        let path = Path::new("/test/speaker helper");
        let nice = Path::new("/usr/bin/nice");
        let cpu = speaker_command(path, Backend::Cpu);
        if nice.is_file() {
            assert_eq!(cpu.get_program(), nice);
            assert!(cpu.get_args().any(|arg| arg == path));
        } else {
            assert_eq!(cpu.get_program(), path);
        }
        for backend in [Backend::CoreMl, Backend::Cuda] {
            assert_eq!(speaker_command(path, backend).get_program(), path);
        }
    }

    #[test]
    fn macos_bundle_resolves_models_and_libraries_to_sibling_locations() {
        let contents = Path::new("Sonafolio Preview.app/Contents");
        let resources = contents.join("Resources/runtimes/speakers");
        assert_eq!(
            macos_bundle_speaker_resources(&contents.join("MacOS")),
            Some(resources.clone())
        );
        assert_eq!(
            macos_bundle_frameworks(&resources),
            Some(contents.join("Frameworks"))
        );
        assert_eq!(macos_bundle_speaker_resources(Path::new("release")), None);
        assert_eq!(
            macos_bundle_frameworks(Path::new("release/runtimes/speakers")),
            None
        );
    }

    #[test]
    fn speaker_overlap_is_independent_of_repeated_boundaries() {
        let span = |start_ms, end_ms, cluster| SpeakerSpan {
            start_ms,
            end_ms,
            cluster,
        };
        let spans = [
            span(100, 800, 0),
            span(200, 400, 0),
            span(100, 350, 1),
            span(650, 950, 1),
            span(800, 950, 2),
            span(950, 1000, 3),
        ];
        assert_eq!(
            overlapping_speech(&spans),
            vec![
                TimeRange {
                    start_ms: 100,
                    end_ms: 350
                },
                TimeRange {
                    start_ms: 650,
                    end_ms: 950
                }
            ]
        );
    }
}
