//! Bounded summary generation and the compatible per-session summary sidecar.
//! The application supplies either local runtime paths or an opted-in remote endpoint.
pub mod calibration;
pub mod chat_store;
pub mod embeddings;
pub mod evidence;
mod inference;
pub mod meeting_prep;
pub mod question;
pub mod recap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PROMPT_VERSION: u32 = 5;
const COMPLETE: &str = "<!-- LOCALSCRIBE_SUMMARY_COMPLETE -->";
const INCOMPLETE_SUMMARY: &str =
    "The model could not finish this summary. No revision was saved. Try another summary model.";
const MAX_OUTPUT: usize = 8192;
const MAP_OUTPUT: usize = 600;
const MAX_DEPTH: usize = 2;
const MAX_CONTEXT: usize = 32768;

#[derive(Clone, Debug)]
pub struct TranscriptLine {
    pub at_ms: u64,
    pub speaker: String,
    pub text: String,
    pub marker: bool,
}

pub struct SummaryRequest<'a> {
    pub session_id: &'a str,
    pub session_dir: &'a Path,
    pub transcript_version: &'a str,
    pub transcript: &'a [TranscriptLine],
    pub source_language: Option<&'a str>,
    pub requested_language: Option<&'a str>,
    pub model_name: &'a str,
    pub model_path: &'a Path,
    pub model_sha256: &'a str,
    pub model_context: u32,
}

#[derive(Clone)]
pub struct SummaryRuntime {
    /// Path to llama.cpp's `llama-server` or a compatible `llama-cli` executable.
    pub executable: PathBuf,
    /// Optional llama.cpp offload limit. `Some(0)` forces CPU for qualification or
    /// low-memory systems; `None` leaves the selected runtime's normal backend policy.
    pub gpu_layers: Option<u32>,
    pub attempt_timeout: Duration,
    pub job_timeout: Duration,
    remote: Option<RemoteRuntime>,
    startup_fallback: Option<LocalFallback>,
    preferred_cuda: bool,
}

#[derive(Clone)]
struct LocalFallback {
    executable: PathBuf,
    gpu_layers: Option<u32>,
}

#[derive(Clone)]
struct RemoteRuntime {
    model: String,
    client: Arc<localscribe_inference::Client>,
}

impl SummaryRuntime {
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            gpu_layers: None,
            attempt_timeout: Duration::from_secs(600),
            job_timeout: Duration::from_secs(1800),
            remote: None,
            startup_fallback: None,
            preferred_cuda: false,
        }
    }

    /// Record the intended backend for the compatible summary provenance field.
    pub fn with_cuda_preference(mut self) -> Self {
        self.preferred_cuda = true;
        self
    }

    /// Allows a local job to try one alternate engine if its primary engine cannot
    /// start. Both engines use the same verified model and share the job deadline.
    pub fn with_local_startup_fallback(
        mut self,
        executable: impl Into<PathBuf>,
        gpu_layers: Option<u32>,
    ) -> Self {
        let executable = executable.into();
        if !self.is_remote() && (self.executable != executable || self.gpu_layers != gpu_layers) {
            self.startup_fallback = Some(LocalFallback {
                executable,
                gpu_layers,
            });
        }
        self
    }

    pub fn remote(endpoint: localscribe_inference::Endpoint) -> Result<Self, SummaryError> {
        let model = endpoint.model().to_owned();
        let client = localscribe_inference::Client::new(endpoint).map_err(remote_error)?;
        Ok(Self {
            remote: Some(RemoteRuntime {
                model,
                client: Arc::new(client),
            }),
            ..Self::new(PathBuf::new())
        })
    }

    fn is_remote(&self) -> bool {
        self.remote.is_some()
    }

    fn has_local_executable(&self) -> bool {
        self.executable.is_file()
            || self
                .startup_fallback
                .as_ref()
                .is_some_and(|fallback| fallback.executable.is_file())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRef {
    pub file: String,
    pub sha256: String,
    pub backend: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryVersion {
    pub id: String,
    pub created_at: String,
    pub source_transcript_version: String,
    pub model: ModelRef,
    pub prompt_version: u32,
    pub content_markdown: String,
    pub stale: bool,
    #[serde(default)]
    pub cuda_fell_to_cpu: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revised_from: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SummariesFile {
    #[serde(default = "schema_one")]
    pub schema_version: u32,
    #[serde(default)]
    pub versions: Vec<SummaryVersion>,
}
fn schema_one() -> u32 {
    1
}

#[derive(Debug)]
pub enum SummaryError {
    Io(io::Error),
    Cancelled,
    Deadline,
    Invalid(String),
    Startup(String),
    Generation(String),
    Remote(localscribe_inference::Error),
}
impl std::fmt::Display for SummaryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Cancelled => write!(f, "Summary generation was cancelled."),
            Self::Deadline => write!(f, "Summary generation exceeded its time limit."),
            Self::Invalid(s) | Self::Startup(s) | Self::Generation(s) => write!(f, "{s}"),
            Self::Remote(error) => std::fmt::Display::fmt(error, f),
        }
    }
}
impl std::error::Error for SummaryError {}
impl From<io::Error> for SummaryError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

fn remote_error(error: localscribe_inference::Error) -> SummaryError {
    match error {
        localscribe_inference::Error::Cancelled => SummaryError::Cancelled,
        localscribe_inference::Error::Deadline { .. } => SummaryError::Deadline,
        error => SummaryError::Remote(error),
    }
}

/// Reads/writes `<session>/assistant/summaries.json`; new versions append and older
/// summaries remain intact. Writes replace atomically, matching the .NET sidecar shape.
pub struct SummaryStore;
impl SummaryStore {
    pub const MAX_REVIEW_BYTES: usize = 512 * 1024;

    pub fn load(session_dir: &Path) -> Result<Vec<SummaryVersion>, SummaryError> {
        let path = session_dir.join("assistant/summaries.json");
        match fs::read(path) {
            Ok(bytes) => {
                let file: SummariesFile = serde_json::from_slice(&bytes)
                    .map_err(|e| SummaryError::Invalid(format!("Invalid summaries.json: {e}")))?;
                if file.schema_version > 1 {
                    return Err(SummaryError::Invalid(
                        "This summaries.json was created by a newer version.".into(),
                    ));
                }
                Ok(file.versions)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }
    pub fn append(session_dir: &Path, summary: SummaryVersion) -> Result<(), SummaryError> {
        Self::append_version(session_dir, |_| Ok(summary)).map(|_| ())
    }

    /// Append a human-reviewed copy of a saved revision, preserving its source.
    pub fn save_review(
        session_dir: &Path,
        source_id: &str,
        expected_content: &str,
        edited_content: &str,
    ) -> Result<Vec<SummaryVersion>, SummaryError> {
        let edited = edited_content.trim();
        if edited.is_empty() || edited.len() > Self::MAX_REVIEW_BYTES {
            return Err(SummaryError::Invalid(
                "Enter a nonempty summary of at most 512 KiB.".into(),
            ));
        }
        let (_, revisions) = Self::append_version(session_dir, |versions| {
            let source = versions
                .iter()
                .find(|version| {
                    version.id == source_id && version.content_markdown == expected_content
                })
                .ok_or_else(|| {
                    SummaryError::Invalid(
                        "The original summary changed. Open it again to review.".into(),
                    )
                })?;
            Ok(SummaryVersion {
                id: next_summary_id(versions),
                created_at: timestamp_now(),
                content_markdown: edited.replace("\r\n", "\n"),
                revised_from: Some(source.id.clone()),
                ..source.clone()
            })
        })?;
        Ok(revisions)
    }

    fn append_version(
        session_dir: &Path,
        create: impl FnOnce(&[SummaryVersion]) -> Result<SummaryVersion, SummaryError>,
    ) -> Result<(SummaryVersion, Vec<SummaryVersion>), SummaryError> {
        fs::create_dir_all(session_dir)?;
        let _lock = localscribe_notebook::lock_session(session_dir)?;
        let mut versions = Self::load(session_dir)?;
        let revision = create(&versions)?;
        versions.push(revision.clone());
        let path = session_dir.join("assistant/summaries.json");
        let parent = path.parent().expect("summary path has parent");
        fs::create_dir_all(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        let file = SummariesFile {
            schema_version: 1,
            versions,
        };
        serde_json::to_writer_pretty(&mut tmp, &file)
            .map_err(|e| SummaryError::Invalid(e.to_string()))?;
        tmp.write_all(b"\n")?;
        tmp.as_file().sync_all()?;
        tmp.persist(&path).map_err(|e| SummaryError::Io(e.error))?;
        Ok((revision, file.versions))
    }

    pub fn mark_transcript_stale(session_dir: &Path, version: &str) -> Result<(), SummaryError> {
        let path = session_dir.join("assistant/summaries.json");
        if !session_dir.try_exists()? {
            return Ok(());
        }
        let _lock = localscribe_notebook::lock_session(session_dir)?;
        let previous = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let mut file: serde_json::Value = serde_json::from_slice(&previous)
            .map_err(|error| SummaryError::Invalid(format!("Invalid summaries.json: {error}")))?;
        if file
            .get("schemaVersion")
            .is_some_and(|version| version.as_u64().is_none_or(|version| version > 1))
        {
            return Err(SummaryError::Invalid(
                "Unsupported summary file format.".into(),
            ));
        }
        let versions = file["versions"]
            .as_array_mut()
            .ok_or_else(|| SummaryError::Invalid("Invalid summary versions.".into()))?;
        let mut changed = false;
        for summary in versions {
            if summary["sourceTranscriptVersion"] == version && summary["stale"] != true {
                summary["stale"] = serde_json::Value::Bool(true);
                changed = true;
            }
        }
        if !changed {
            return Ok(());
        }
        let parent = path.parent().unwrap();
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut tmp, &file)
            .map_err(|e| SummaryError::Invalid(e.to_string()))?;
        tmp.write_all(b"\n")?;
        tmp.as_file().sync_all()?;
        if fs::read(&path)? != previous {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Summaries changed while saving.",
            )
            .into());
        }
        tmp.persist(path).map_err(|e| SummaryError::Io(e.error))?;
        Ok(())
    }
}

fn next_summary_id(versions: &[SummaryVersion]) -> String {
    let mut index = versions.len() + 1;
    loop {
        let id = format!("s{index}");
        if versions.iter().all(|version| version.id != id) {
            return id;
        }
        index += 1;
    }
}

pub struct SummaryGenerator;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SummaryPhase {
    ReadingTranscript,
    CombiningNotes,
    Generating,
    SwitchingEngine,
    Retrying,
}

#[derive(Debug)]
pub enum SummaryProgress<'a> {
    Phase(SummaryPhase),
    Preview(&'a str),
}

impl SummaryGenerator {
    /// Generates only from the caller's selected transcript snapshot, then appends after
    /// successful completion.
    pub fn generate_and_append(
        request: SummaryRequest<'_>,
        runtime: &SummaryRuntime,
        cancel: Arc<AtomicBool>,
        mut progress: impl FnMut(SummaryPhase),
    ) -> Result<SummaryVersion, SummaryError> {
        Self::generate_and_append_with_preview(request, runtime, cancel, |event| {
            if let SummaryProgress::Phase(phase) = event {
                progress(phase);
            }
        })
    }

    /// Also reports the stream of the first draft when the engine supports it.
    pub fn generate_and_append_with_preview(
        request: SummaryRequest<'_>,
        runtime: &SummaryRuntime,
        cancel: Arc<AtomicBool>,
        mut progress: impl FnMut(SummaryProgress<'_>),
    ) -> Result<SummaryVersion, SummaryError> {
        if request.session_id.trim().is_empty() || request.transcript_version.trim().is_empty() {
            return Err(SummaryError::Invalid(
                "A session and transcript version are required.".into(),
            ));
        }
        if !runtime.is_remote()
            && (request.model_name.trim().is_empty()
                || !request.model_path.is_file()
                || !runtime.has_local_executable())
        {
            return Err(SummaryError::Invalid(
                "Choose an installed local summary model and runtime.".into(),
            ));
        }
        let started = Instant::now();
        let actual_sha256 = if runtime.is_remote() {
            String::new()
        } else {
            sha256_file(request.model_path, &cancel, started, runtime.job_timeout)?
        };
        if !runtime.is_remote()
            && !request.model_sha256.trim().is_empty()
            && !request.model_sha256.eq_ignore_ascii_case(&actual_sha256)
        {
            return Err(SummaryError::Invalid("The selected model file changed after it was verified. Recheck the model before generating a summary.".into()));
        }
        let context = (request.model_context as usize).clamp(4096, MAX_CONTEXT);
        let mut evidence = String::new();
        for line in request
            .transcript
            .iter()
            .filter(|l| !l.marker && !l.text.trim().is_empty())
        {
            evidence.push_str(&format!(
                "{}: {}\n",
                if line.speaker.trim().is_empty() {
                    "Speaker"
                } else {
                    line.speaker.trim()
                },
                strip_timestamp(&line.text)
            ));
        }
        if evidence.trim().is_empty() {
            return Err(SummaryError::Invalid(
                "There is no transcript text to summarize.".into(),
            ));
        }
        let language = language_instruction(request.requested_language, request.source_language)?;
        let mut content = evidence;
        let mut generation = GenerationContext {
            job: inference::Job::new(runtime),
            model: request.model_path,
            cancel: &cancel,
            started,
            progress: &mut progress,
            incomplete_message: INCOMPLETE_SUMMARY,
        };
        let mut depth = 0;
        while estimate_tokens(&prompt(
            &language,
            &content,
            "Create a concise, faithful summary.",
        )) > context * 80 / 100
        {
            if depth >= MAX_DEPTH {
                return Err(SummaryError::Generation(
                    "This transcript is too long to summarize within the model's context limit."
                        .into(),
                ));
            }
            (generation.progress)(SummaryProgress::Phase(if depth == 0 {
                SummaryPhase::ReadingTranscript
            } else {
                SummaryPhase::CombiningNotes
            }));
            let budget_chars = (context * 80 / 100).saturating_sub(MAP_OUTPUT) * 2;
            let chunks = split_chars(&content, budget_chars.max(1000));
            let mut mapped = Vec::new();
            for (i, chunk) in chunks.iter().enumerate() {
                check(cancel.as_ref(), started, runtime.job_timeout)?;
                let p = format!(
                    "You are making notes for a later summary. Preserve key facts, names, decisions, commitments, and uncertainty. Never invent.\n{language}\nTranscript part {} of {}:\n{}\nReturn concise notes and finish with this exact final line: {COMPLETE}",
                    i + 1,
                    chunks.len(),
                    chunk
                );
                mapped.push(
                    run_complete(&mut generation, &p, context, MAP_OUTPUT, false)?.transcript,
                );
            }
            content = mapped.join("\n\n");
            depth += 1;
        }
        (generation.progress)(SummaryProgress::Phase(SummaryPhase::Generating));
        let prompt = prompt(
            &language,
            &content,
            "Summarize faithfully using the requested sections. State briefly when a section has no evidence. Do not infer or add facts.",
        );
        let result = run_complete(
            &mut generation,
            &prompt,
            context,
            MAX_OUTPUT.min(context / 3),
            true,
        )?;
        check(cancel.as_ref(), started, runtime.job_timeout)?;
        let model_file = result.model_file(request.model_path);
        let (version, _) = SummaryStore::append_version(request.session_dir, |versions| {
            check(&cancel, started, runtime.job_timeout)?;
            Ok(SummaryVersion {
                id: next_summary_id(versions),
                created_at: timestamp_now(),
                source_transcript_version: request.transcript_version.to_owned(),
                model: ModelRef {
                    file: model_file,
                    sha256: actual_sha256,
                    backend: result.backend.into(),
                },
                prompt_version: PROMPT_VERSION,
                content_markdown: result.transcript,
                stale: false,
                cuda_fell_to_cpu: runtime.preferred_cuda && result.backend == "cpu",
                requested_language: request.requested_language.map(str::to_owned),
                source_language: request.source_language.map(str::to_owned),
                revised_from: None,
            })
        })?;
        Ok(version)
    }
}

fn prompt(language: &str, body: &str, instruction: &str) -> String {
    format!(
        "You are a careful meeting assistant. Ground every statement in the transcript. Preserve important names, dates, numbers, decisions, and uncertainty. Do not invent. Do not show analysis or reasoning; return only the finished Markdown summary.\n{language}\nUse exactly four Markdown sections, in this order: summary, key topics, key statements, follow-ups and commitments. Write every heading in the requested output language. State briefly when a section has no evidence.\n{instruction}\nFinish the complete output with this exact final line: {COMPLETE}\n\nTranscript:\n{body}"
    )
}
fn language_instruction(
    requested: Option<&str>,
    source: Option<&str>,
) -> Result<String, SummaryError> {
    let value = requested.unwrap_or("").trim();
    if value.is_empty()
        || value.eq_ignore_ascii_case("auto")
        || value.eq_ignore_ascii_case("follow transcript")
    {
        Ok(format!(
            "Write headings and all content in the transcript language (detected language: {}). Preserve mixed-language speech naturally.",
            source.filter(|s| !s.trim().is_empty()).unwrap_or("unknown")
        ))
    } else if value.len() > 80
        || !value
            .chars()
            .all(|c| c.is_alphabetic() || " -()/".contains(c))
    {
        Err(SummaryError::Invalid(
            "Enter a language name of up to 80 letters.".into(),
        ))
    } else {
        Ok(format!(
            "Write the entire output in {value}; preserve names and quotations."
        ))
    }
}
struct GenerationContext<'a, F> {
    job: inference::Job,
    model: &'a Path,
    cancel: &'a Arc<AtomicBool>,
    started: Instant,
    progress: &'a mut F,
    incomplete_message: &'static str,
}

fn run_complete<F>(
    generation: &mut GenerationContext<'_, F>,
    p: &str,
    context: usize,
    output: usize,
    show_preview: bool,
) -> Result<inference::InferenceOutput, SummaryError>
where
    F: FnMut(SummaryProgress<'_>),
{
    let original = p.to_owned();
    let attempts = if generation.job.runtime.is_remote() {
        1
    } else {
        2
    };
    for attempt in 0..attempts {
        check(
            generation.cancel.as_ref(),
            generation.started,
            generation.job.runtime.job_timeout,
        )?;
        let prompt_text = if attempt == 0 {
            original.clone()
        } else {
            format!(
                "Use short complete points and include all requested sections. Generate a fresh complete draft from the original evidence.\n{original}"
            )
        };
        let mut raw = generation.job.run(
            inference::Prompt {
                model: generation.model,
                text: &prompt_text,
                context,
                output_tokens: if attempt == 0 {
                    output
                } else {
                    output.saturating_mul(2).min(MAX_OUTPUT)
                },
                temperature: None,
                // Keep the first draft visible while a short, bounded retry
                // finishes. Only the completed version can replace the draft.
                preview: (show_preview && attempt == 0).then_some(inference::PreviewMarkers {
                    start: None,
                    end: COMPLETE,
                }),
            },
            generation.cancel,
            generation.started,
            |event| match event {
                inference::Progress::SwitchingEngine => {
                    (generation.progress)(SummaryProgress::Phase(SummaryPhase::SwitchingEngine));
                }
                inference::Progress::Preview(text) => {
                    (generation.progress)(SummaryProgress::Preview(text));
                }
            },
        )?;
        if let Some((text, _)) = raw.transcript.rsplit_once(COMPLETE) {
            let text = extract_cli_response(text);
            if !text.is_empty() && !incomplete(text) {
                raw.transcript = text.to_owned();
                return Ok(raw);
            }
        }
        if attempt + 1 < attempts {
            (generation.progress)(SummaryProgress::Phase(SummaryPhase::Retrying));
        }
    }
    Err(SummaryError::Generation(
        generation.incomplete_message.into(),
    ))
}
fn check(cancel: &AtomicBool, started: Instant, deadline: Duration) -> Result<(), SummaryError> {
    if cancel.load(Ordering::Relaxed) {
        Err(SummaryError::Cancelled)
    } else if started.elapsed() > deadline {
        Err(SummaryError::Deadline)
    } else {
        Ok(())
    }
}
fn sha256_file(
    path: &Path,
    cancel: &AtomicBool,
    started: Instant,
    deadline: Duration,
) -> Result<String, SummaryError> {
    let mut f = fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut b = vec![0; 1024 * 1024];
    loop {
        check(cancel, started, deadline)?;
        let n = f.read(&mut b)?;
        if n == 0 {
            break;
        }
        h.update(&b[..n]);
    }
    Ok(hex::encode(h.finalize()))
}
fn estimate_tokens(s: &str) -> usize {
    s.chars().count().div_ceil(2)
}
fn split_chars(s: &str, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while rest.len() > limit {
        let mut n = limit.min(rest.len());
        while !rest.is_char_boundary(n) {
            n -= 1;
        }
        let cut = rest[..n]
            .rfind('\n')
            .filter(|p| *p > limit / 2)
            .unwrap_or(n);
        out.push(rest[..cut].to_owned());
        rest = &rest[cut..];
    }
    if !rest.is_empty() {
        out.push(rest.to_owned());
    }
    out
}
fn strip_timestamp(s: &str) -> &str {
    s.strip_prefix('[')
        .and_then(|x| x.find(']').map(|i| &x[i + 1..]))
        .unwrap_or(s)
        .trim()
}
fn incomplete(s: &str) -> bool {
    let lines = s
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>();
    lines.is_empty() || lines.iter().all(|l| l.starts_with('#'))
}
fn extract_cli_response(raw: &str) -> &str {
    let text = raw
        .rsplit_once("\nAssistant:")
        .map(|(_, response)| response.trim())
        .or_else(|| raw.strip_prefix("Assistant:").map(str::trim))
        .unwrap_or_else(|| raw.trim());
    if let Some(thought) = text.strip_prefix("[Start thinking]") {
        thought
            .split_once("[End thinking]")
            .map_or("", |(_, response)| response.trim())
    } else {
        text
    }
}
fn timestamp_now() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let days = (d.as_secs() / 86_400) as i64;
    let sod = d.as_secs() % 86_400;
    // Gregorian civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += if month <= 2 { 1 } else { 0 };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:07}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60,
        d.subsec_nanos() / 100
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_verification_fits_a_small_background_thread_stack() {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), b"catalog model fixture").unwrap();
        let path = file.path().to_owned();
        let digest = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                sha256_file(
                    &path,
                    &AtomicBool::new(false),
                    Instant::now(),
                    Duration::from_secs(5),
                )
                .unwrap()
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(
            digest,
            hex::encode(Sha256::digest(b"catalog model fixture"))
        );
    }

    #[test]
    fn sidecar_uses_dotnet_camel_case_and_preserves_versions() {
        let d = tempfile::tempdir().unwrap();
        let s = SummaryVersion {
            id: "s1".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            source_transcript_version: "v1".into(),
            model: ModelRef {
                file: "model.gguf".into(),
                sha256: "abc".into(),
                backend: "unknown".into(),
            },
            prompt_version: 5,
            content_markdown: "hi".into(),
            stale: false,
            cuda_fell_to_cpu: false,
            requested_language: None,
            source_language: None,
            revised_from: None,
        };
        SummaryStore::append(d.path(), s.clone()).unwrap();
        SummaryStore::append(d.path(), s).unwrap();
        let b = fs::read_to_string(d.path().join("assistant/summaries.json")).unwrap();
        assert!(b.contains("sourceTranscriptVersion"));
        assert_eq!(SummaryStore::load(d.path()).unwrap().len(), 2);
    }

    #[test]
    fn stale_marking_accepts_legacy_summary_files() {
        let session = tempfile::tempdir().unwrap();
        let output = session.path().join("assistant/summaries.json");
        fs::create_dir(output.parent().unwrap()).unwrap();
        fs::write(&output, br#"{"versions":[{"sourceTranscriptVersion":"v1","futureData":true},{"sourceTranscriptVersion":"v2"}]}"#).unwrap();
        SummaryStore::mark_transcript_stale(session.path(), "v1").unwrap();
        let updated: serde_json::Value =
            serde_json::from_slice(&fs::read(output).unwrap()).unwrap();
        assert_eq!(updated["versions"][0]["stale"], true);
        assert_eq!(updated["versions"][0]["futureData"], true);
        assert!(updated["versions"][1]["stale"].is_null());
    }

    #[test]
    fn reviewed_revisions_preserve_the_dotnet_source_and_receive_distinct_ids() {
        let session = tempfile::tempdir().unwrap();
        let path = session.path();
        let file = path.join("assistant/summaries.json");
        fs::create_dir(file.parent().unwrap()).unwrap();
        let original = r#"{"schemaVersion":1,"versions":[{"id":"s1",
"createdAt":"2026-03-16T12:00:00Z","sourceTranscriptVersion":"v2",
"model":{"file":"model.gguf","sha256":"abc","backend":"vulkan"},"promptVersion":4,
"contentMarkdown":"Old draft.","stale":true,"cudaFellToCpu":false,
"requestedLanguage":"French","sourceLanguage":"English"}]}"#;
        fs::write(&file, original).unwrap();
        for (expected, edited) in [("Different original.", "Reviewed."), ("Old draft.", "  ")] {
            assert!(matches!(
                SummaryStore::save_review(path, "s1", expected, edited),
                Err(SummaryError::Invalid(_))
            ));
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), original);

        std::thread::scope(|scope| {
            let a = scope.spawn(|| {
                SummaryStore::save_review(path, "s1", "Old draft.", "  First\r\nreview.  ")
            });
            let b = scope
                .spawn(|| SummaryStore::save_review(path, "s1", "Old draft.", " Second review. "));
            a.join().unwrap().unwrap();
            b.join().unwrap().unwrap();
        });
        let versions = SummaryStore::load(path).unwrap();
        assert_eq!(
            versions
                .iter()
                .map(|version| version.id.as_str())
                .collect::<Vec<_>>(),
            ["s1", "s2", "s3"]
        );
        assert_eq!(versions[0].content_markdown, "Old draft.");
        for revision in &versions[1..] {
            assert!(
                ["First\nreview.", "Second review."].contains(&revision.content_markdown.as_str())
            );
            assert_eq!(revision.revised_from.as_deref(), Some("s1"));
            assert_eq!(revision.source_transcript_version, "v2");
            assert_eq!(revision.model.backend, "vulkan");
            assert_eq!(revision.model.sha256, "abc");
            assert_eq!(revision.prompt_version, 4);
            assert_eq!(revision.requested_language.as_deref(), Some("French"));
            assert_eq!(revision.source_language.as_deref(), Some("English"));
            assert!(revision.stale);
        }
    }

    #[test]
    fn marker_and_empty_lines_are_filtered() {
        let l = [
            TranscriptLine {
                at_ms: 0,
                speaker: "A".into(),
                text: "hello".into(),
                marker: false,
            },
            TranscriptLine {
                at_ms: 0,
                speaker: "".into(),
                text: "Recording started".into(),
                marker: true,
            },
        ];
        let s = l
            .iter()
            .filter(|x| !x.marker)
            .map(|x| x.text.as_str())
            .collect::<String>();
        assert_eq!(s, "hello");
    }
    #[test]
    fn splits_on_utf8_boundaries() {
        assert_eq!(split_chars(&"é".repeat(25), 17).concat(), "é".repeat(25));
    }
    #[test]
    fn cli_chat_output_excludes_echoed_user_prompt() {
        assert_eq!(
            extract_cli_response("User:\nprivate prompt\n\nAssistant:\nSummary."),
            "Summary."
        );
    }
    #[test]
    fn timestamp_is_dotnet_readable_rfc3339() {
        let t = timestamp_now();
        assert!(t.ends_with('Z'));
        assert_eq!(t.len(), 28);
        assert_eq!(t.as_bytes()[4], b'-');
        assert_eq!(t.as_bytes()[10], b'T');
    }
    #[cfg(unix)]
    #[test]
    fn local_cli_subprocess_returns_completion_sentinel() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let script = d.path().join("fake-llama");
        fs::write(&script,"#!/bin/sh\nout=\nwhile [ $# -gt 0 ]; do if [ \"$1\" = \"-o\" ]; then shift; out=$1; fi; shift; done\nprintf '# Summary\\n\\nAll good.\\n<!-- LOCALSCRIBE_SUMMARY_COMPLETE -->\\n' > \"$out\"\n").unwrap();
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).unwrap();
        let model = d.path().join("m.gguf");
        fs::write(&model, b"fake").unwrap();
        let runtime = SummaryRuntime {
            attempt_timeout: Duration::from_secs(2),
            job_timeout: Duration::from_secs(3),
            ..SummaryRuntime::new(script)
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let mut no_progress = |_: SummaryProgress<'_>| {};
        let mut generation = GenerationContext {
            job: inference::Job::new(&runtime),
            model: &model,
            cancel: &cancel,
            started,
            progress: &mut no_progress,
            incomplete_message: INCOMPLETE_SUMMARY,
        };
        let text = run_complete(&mut generation, "prompt", 4096, 100, false).unwrap();
        assert_eq!(text.transcript, "# Summary\n\nAll good.");
    }
    #[cfg(unix)]
    #[test]
    fn local_cli_incomplete_output_is_retried_once_then_rejected() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let script = d.path().join("fake-llama");
        fs::write(&script, "#!/bin/sh\nout=\nwhile [ $# -gt 0 ]; do if [ \"$1\" = \"-o\" ]; then shift; out=$1; fi; shift; done\nprintf 'unfinished output' > \"$out\"\n").unwrap();
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).unwrap();
        let model = d.path().join("m.gguf");
        fs::write(&model, b"fake").unwrap();
        let runtime = SummaryRuntime {
            attempt_timeout: Duration::from_secs(2),
            job_timeout: Duration::from_secs(3),
            ..SummaryRuntime::new(script)
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let mut no_progress = |_: SummaryProgress<'_>| {};
        let mut generation = GenerationContext {
            job: inference::Job::new(&runtime),
            model: &model,
            cancel: &cancel,
            started: Instant::now(),
            progress: &mut no_progress,
            incomplete_message: INCOMPLETE_SUMMARY,
        };
        let err = run_complete(&mut generation, "prompt", 4096, 100, false)
            .err()
            .expect("an unfinished response must fail");
        assert!(matches!(err, SummaryError::Generation(_)));
    }

    /// Opt-in real-model qualification. Supply absolute Windows paths through the
    /// PowerShell helper: LOCALSCRIBE_LLAMA_CLI and LOCALSCRIBE_GEMMA_E4B.
    #[test]
    fn official_llama_cli_gemma_e4b_french_synthetic() {
        run_real_fixture("LOCALSCRIBE_GEMMA_E4B", "Gemma 4 E4B Q4_0");
    }

    #[test]
    fn official_llama_cli_gemma_12b_french_synthetic() {
        run_real_fixture("LOCALSCRIBE_GEMMA_12B", "Gemma 4 12B Q4_0");
    }

    fn run_real_fixture(model_env: &str, model_name: &str) {
        let (Ok(cli), Ok(model)) = (
            std::env::var("LOCALSCRIBE_LLAMA_CLI"),
            std::env::var(model_env),
        ) else {
            eprintln!("Skipping real llama.cpp qualification; {model_env} was not supplied.");
            return;
        };
        let cli = PathBuf::from(cli);
        let model = PathBuf::from(model);
        let fallback_session = tempfile::tempdir().unwrap();
        let session_dir = std::env::var_os("LOCALSCRIBE_SUMMARY_OUTPUT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| fallback_session.path().to_owned());
        fs::create_dir_all(&session_dir).unwrap();
        let prior_versions = SummaryStore::load(&session_dir).unwrap().len();
        let transcript = [
            TranscriptLine { at_ms: 12_000, speaker: "Maëlle Le Guen".into(), text: "Pour Boréalys, on retire le 12 juin. La livraison est confirmée le 19 juin.".into(), marker: false },
            TranscriptLine { at_ms: 31_000, speaker: "Idriss".into(), text: "Je transmets le devis à Maëlle le 16 juin. Le budget de 18 000 euros reste une proposition.".into(), marker: false },
        ];
        let mut runtime = SummaryRuntime::new(cli);
        runtime.gpu_layers = std::env::var("LOCALSCRIBE_GPU_LAYERS")
            .ok()
            .and_then(|value| value.parse().ok())
            .or(Some(0));
        runtime.attempt_timeout = Duration::from_secs(600);
        runtime.job_timeout = Duration::from_secs(900);
        let result = SummaryGenerator::generate_and_append(
            SummaryRequest {
                session_id: "synthetic-french-qualification",
                session_dir: &session_dir,
                transcript_version: "v1",
                transcript: &transcript,
                source_language: Some("French"),
                requested_language: Some("French"),
                model_name,
                model_path: &model,
                model_sha256: "",
                model_context: 8192,
            },
            &runtime,
            Arc::new(AtomicBool::new(false)),
            |phase| eprintln!("summary phase: {phase:?}"),
        )
        .unwrap();
        println!(
            "Synthetic French summary from {model_name}:\n{}",
            result.content_markdown
        );
        assert!(result.content_markdown.to_lowercase().contains("boréalys"));
        assert!(result.content_markdown.contains("19 juin"));
        assert!(
            !result
                .content_markdown
                .contains("LOCALSCRIBE_SUMMARY_COMPLETE")
        );
        assert_eq!(
            SummaryStore::load(&session_dir).unwrap().len(),
            prior_versions + 1
        );
    }
}
