mod audio;
mod clustering;
mod native;
mod parakeet;

use native::SpeakerEngine;
use sonafolio_speakers::{
    Analysis, Backend, Job, ProbeComparison, Request, Response, Runtime, SpeakerSpan, TimeRange,
    overlapping_speech,
};
use std::{
    env,
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Instant,
};

struct Progress {
    file: File,
    last: u8,
}

impl Progress {
    fn report(&mut self, value: u8) {
        if value > self.last {
            self.last = value;
            let _ = writeln!(self.file, "{value}");
        }
    }
}

fn main() -> ExitCode {
    match command() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn command() -> io::Result<()> {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    match arguments.as_slice() {
        [operation, directory] if operation == "--probe" => {
            open_engine(Path::new(directory), Backend::Cpu, None)?.probe()?;
            println!("The local speaker runtime is ready.");
            Ok(())
        }
        [operation, directory, fixture] if operation == "--probe" => {
            let engine = open_engine(Path::new(directory), Backend::Cpu, None)?;
            probe_fixture(&engine, Path::new(fixture), true)?;
            println!("The local speaker runtime passed the speech fixture.");
            Ok(())
        }
        [operation, directory, fixture, workload] if operation == "--probe-provider" => {
            let backend = configured_backend();
            let diarization = probe_diarization(workload)?;
            let profiles = tempfile::tempdir()?;
            // ORT traces describe only the bundled public fixture. Close the Sherpa sessions
            // before reading their profiles and discard the traces with this private directory.
            let engine = open_engine(Path::new(directory), backend, Some(profiles.path()))?;
            probe_fixture(&engine, Path::new(fixture), diarization)?;
            drop(engine);
            for model in ["embedding", "segmentation"]
                .into_iter()
                .take(if diarization { 2 } else { 1 })
            {
                if !profile_executed(profiles.path(), model, backend.execution_provider())? {
                    return Err(io::Error::other(
                        "The speaker model did not execute on the requested provider.",
                    ));
                }
            }
            Ok(())
        }
        [operation, directory, fixture, workload] if operation == "--probe-comparison" => {
            let engine = open_engine(Path::new(directory), configured_backend(), None)?;
            let result =
                compare_fixture(&engine, Path::new(fixture), probe_diarization(workload)?)?;
            serde_json::to_writer(io::stdout().lock(), &result).map_err(io::Error::other)
        }
        [operation, directory] if operation == "--job" => run_job(&PathBuf::from(directory)),
        [operation, runtime, model, fixture] if operation == "--probe-parakeet" => {
            let engine = parakeet::ParakeetEngine::open(Path::new(runtime), Path::new(model), 3)?;
            let audio = audio::read(Path::new(fixture))?;
            let text = engine.transcribe(&audio)?;
            if text.split_whitespace().count() < 5 {
                return Err(io::Error::other(
                    "Parakeet did not transcribe the speech fixture.",
                ));
            }
            println!("Parakeet passed the speech fixture.");
            Ok(())
        }
        [operation, runtime, model, threads] if operation == "--parakeet-stream" => {
            let threads = threads
                .to_str()
                .and_then(|value| value.parse::<i32>().ok())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Invalid Parakeet thread count.",
                    )
                })?;
            parakeet::run_protocol(Path::new(runtime), Path::new(model), threads)
        }
        [operation, runtime] if operation == "--live-voice-stream" => {
            run_live_voice_stream(Path::new(runtime))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected --probe RUNTIME_DIRECTORY, --job PRIVATE_JOB_DIRECTORY, --parakeet-stream RUNTIME_DIRECTORY MODEL_DIRECTORY THREADS, or --live-voice-stream RUNTIME_DIRECTORY.",
        )),
    }
}

fn configured_backend() -> Backend {
    env::var("SONAFOLIO_SHERPA_BACKEND")
        .ok()
        .and_then(|name| Backend::from_name(&name))
        .unwrap_or(Backend::Cpu)
}

fn open_engine(
    root: &Path,
    backend: Backend,
    profiles: Option<&Path>,
) -> io::Result<SpeakerEngine> {
    let mut runtime = Runtime::from_directory(root)?;
    if !backend.available(root) {
        return Err(io::Error::other(
            "The Sherpa execution provider is unavailable.",
        ));
    }
    runtime.library = backend.runtime_library(root);
    let config = |model| -> io::Result<CString> {
        let name = backend.name();
        let value = match profiles {
            None => name.to_owned(),
            Some(dir) => {
                let file = dir.join(format!("{model}.conf"));
                let prefix = dir.join(format!("{model}-profile"));
                let prefix = prefix
                    .to_str()
                    .filter(|value| !value.contains(['\n', '\r']))
                    .ok_or_else(|| io::Error::other("Unsupported ONNX Runtime profile path."))?;
                fs::write(&file, format!("ProfilingFilePrefix={prefix}\n"))?;
                format!("{name}:{}", file.display())
            }
        };
        CString::new(value).map_err(io::Error::other)
    };
    SpeakerEngine::open(&runtime, config("embedding")?, config("segmentation")?)
}

fn probe_fixture(engine: &SpeakerEngine, fixture: &Path, diarization: bool) -> io::Result<()> {
    let pcm = audio::read(fixture)?;
    let vector = engine.extractor()?.embed(&pcm[..pcm.len().min(48_000)])?;
    if !vector.iter().any(|value| *value != 0.0)
        || (diarization && engine.harvest(&pcm, &mut |_| {})?.is_empty())
    {
        return Err(io::Error::other(
            "Speaker inference returned no speech or embedding.",
        ));
    }
    Ok(())
}

fn probe_diarization(workload: &std::ffi::OsStr) -> io::Result<bool> {
    match workload.to_str() {
        Some("voice") => Ok(false),
        Some("diarization") => Ok(true),
        _ => Err(io::Error::other("Unknown speaker workload.")),
    }
}

fn compare_fixture(
    engine: &SpeakerEngine,
    fixture: &Path,
    diarization: bool,
) -> io::Result<ProbeComparison> {
    let pcm = audio::read(fixture)?;
    let windows: Vec<_> = pcm
        .chunks(48_000)
        .take(3)
        .filter(|window| window.len() >= 16_000)
        .collect();
    let Some(first) = windows.first() else {
        return Err(io::Error::other(
            "The speaker comparison fixture is too short.",
        ));
    };
    let extractor = engine.extractor()?;
    extractor.embed(first)?;
    let mut spans = Vec::new();
    let mut embeddings = Vec::new();
    let mut durations = [0; 3];
    let embed = || {
        windows
            .iter()
            .map(|window| extractor.embed(window))
            .collect::<io::Result<Vec<_>>>()
    };
    if diarization {
        engine.harvest(&pcm, &mut |_| {})?;
    }
    for duration in &mut durations {
        let started = Instant::now();
        if diarization {
            spans = engine.harvest(&pcm, &mut |_| {})?;
        } else {
            embeddings = embed()?;
        }
        *duration = started.elapsed().as_micros() as u64;
    }
    if diarization {
        embeddings = embed()?;
    }
    durations.sort_unstable();
    Ok(ProbeComparison {
        elapsed_micros: durations[1],
        embeddings,
        spans,
    })
}

fn profile_executed(dir: &Path, model: &str, provider: &str) -> io::Result<bool> {
    let prefix = format!("{model}-profile");
    for file in fs::read_dir(dir)? {
        let file = file?;
        if !file.file_name().to_string_lossy().starts_with(&prefix)
            || file.path().extension().is_none_or(|value| value != "json")
        {
            continue;
        }
        let input = File::open(file.path())?;
        if input.metadata()?.len() > 32 * 1024 * 1024 {
            return Err(io::Error::other(
                "ONNX Runtime profile exceeded the size limit.",
            ));
        }
        let events: Vec<serde_json::Value> =
            serde_json::from_reader(io::BufReader::new(input)).map_err(io::Error::other)?;
        if events.iter().any(|event| {
            event["cat"] == "Node"
                && event["name"]
                    .as_str()
                    .is_some_and(|name| name.ends_with("_kernel_time"))
                && event["args"]["provider"] == provider
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn run_live_voice_stream(runtime_directory: &Path) -> io::Result<()> {
    const READY_MAGIC: u32 = u32::MAX;
    const MIN_SAMPLES: usize = 24_000;
    const MAX_SAMPLES: usize = 160_000;
    const MAX_DIMENSION: usize = 4096;

    let engine = open_engine(runtime_directory, configured_backend(), None)?;
    let extractor = engine.extractor()?;
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let stdout = io::stdout();
    let mut output = stdout.lock();

    // Signal readiness only after loading the native runtime and embedding model successfully.
    output.write_all(&READY_MAGIC.to_le_bytes())?;
    output.flush()?;

    let mut header = [0; 4];
    loop {
        let first = input.read(&mut header[..1])?;
        if first == 0 {
            return Ok(());
        }
        input.read_exact(&mut header[1..])?;
        let count = u32::from_le_bytes(header) as usize;
        if !(MIN_SAMPLES..=MAX_SAMPLES).contains(&count) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid live voice sample duration.",
            ));
        }
        let byte_count = count * std::mem::size_of::<f32>();
        let mut bytes = vec![0; byte_count];
        input.read_exact(&mut bytes)?;
        let samples: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect();
        if samples
            .iter()
            .any(|sample| !sample.is_finite() || sample.abs() > 1.0)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid live voice audio values.",
            ));
        }
        let vector = extractor.embed(&samples)?;
        if !(1..=MAX_DIMENSION).contains(&vector.len())
            || vector.iter().any(|value| !value.is_finite())
            || vector.iter().all(|value| *value == 0.0)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid voice embedding result.",
            ));
        }
        output.write_all(&(vector.len() as u32).to_le_bytes())?;
        for value in vector {
            output.write_all(&value.to_le_bytes())?;
        }
        output.flush()?;
    }
}

fn run_job(directory: &Path) -> io::Result<()> {
    if !directory.is_absolute() {
        return Err(io::Error::other(
            "The speaker job directory must be absolute.",
        ));
    }
    let file = File::open(directory.join("job.json"))?;
    let request: Request =
        serde_json::from_reader(file.take(4 * 1024 * 1024)).map_err(io::Error::other)?;
    if !request.audio.is_absolute() {
        return Err(io::Error::other(
            "The retained audio path must be absolute.",
        ));
    }
    let engine = open_engine(&request.runtime, configured_backend(), None)?;
    let pcm = audio::read(&request.audio)?;
    let mut progress = Progress {
        file: File::create(directory.join("progress.txt"))?,
        last: 0,
    };
    progress.report(1);
    let result = match request.job {
        Job::Analyze { count } => {
            if count.is_some_and(|count| !(1..=32).contains(&count)) {
                return Err(io::Error::other("Choose a speaker count between 1 and 32."));
            }
            Response::Analysis(analyze(&engine, &pcm, count, &mut progress)?)
        }
        Job::Embed { ranges } => Response::Embedding {
            vector: embed(&engine, &pcm, ranges)?,
        },
        Job::EmbedMany { samples } => {
            let extractor = engine.extractor()?;
            let mut vectors = std::collections::BTreeMap::new();
            for (voice, ranges) in samples {
                let vector = extractor.embed(&audio::sample_ranges(&pcm, ranges))?;
                if !vector.is_empty() {
                    vectors.insert(voice, vector);
                }
            }
            Response::Embeddings { vectors }
        }
    };
    // Voice embeddings leave the helper through the private parent pipe.
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &result).map_err(io::Error::other)?;
    output.flush()?;
    progress.report(100);
    Ok(())
}

fn analyze(
    engine: &SpeakerEngine,
    pcm: &[f32],
    count: Option<u32>,
    progress: &mut Progress,
) -> io::Result<Analysis> {
    let segments = engine.harvest(pcm, &mut |percent| {
        progress.report((u16::from(percent) * 84 / 100) as u8);
    })?;
    let detected_overlap = Some(overlapping_speech(&segments));
    let mut ranges: Vec<_> = segments
        .into_iter()
        .map(|span| TimeRange {
            start_ms: span.start_ms,
            end_ms: span.end_ms,
        })
        .collect();
    ranges.dedup();
    let mut spans = Vec::new();
    if !ranges.is_empty() {
        let extractor = engine.extractor()?;
        let mut embeddings = Vec::with_capacity(ranges.len());
        for (index, range) in ranges.iter().copied().enumerate() {
            embeddings.push(extractor.embed(audio::range(pcm, range))?);
            progress.report(84 + (((index + 1) * 14) / ranges.len()) as u8);
        }
        let clusters = clustering::cluster(&ranges, &embeddings, count);
        spans = ranges
            .into_iter()
            .zip(clusters)
            .map(|(range, cluster)| SpeakerSpan {
                start_ms: range.start_ms,
                end_ms: range.end_ms,
                cluster,
            })
            .collect();
    }
    Ok(Analysis {
        spans,
        detected_overlap,
    })
}

fn embed(engine: &SpeakerEngine, pcm: &[f32], ranges: Vec<TimeRange>) -> io::Result<Vec<f32>> {
    let sample = audio::sample_ranges(pcm, ranges);
    let embedding = engine.extractor()?.embed(&sample)?;
    if embedding.is_empty() {
        return Err(io::Error::other(
            "There is not enough retained speech to create a voice sample.",
        ));
    }
    Ok(embedding)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiling_requires_an_executed_node_on_the_expected_provider_and_model() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("embedding-profile_1.json"),
            r#"[
                {"cat":"Session","args":{"provider":"CUDAExecutionProvider"}},
                {"cat":"Node","name":"embedding_kernel_time","args":{"provider":"CPUExecutionProvider"}}
            ]"#,
        )
        .unwrap();
        assert!(profile_executed(directory.path(), "embedding", "CPUExecutionProvider").unwrap());
        assert!(!profile_executed(directory.path(), "embedding", "CUDAExecutionProvider").unwrap());
        assert!(
            !profile_executed(directory.path(), "segmentation", "CPUExecutionProvider").unwrap()
        );
    }
}
