mod audio;
mod clustering;
mod native;
mod parakeet;

use native::SpeakerEngine;
use sonafolio_speakers::{
    Analysis, Job, Request, Response, Runtime, SpeakerSpan, TimeRange, overlapping_speech,
};
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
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
            let runtime = Runtime::from_directory(Path::new(directory))?;
            SpeakerEngine::open(&runtime)?.probe()?;
            println!("The local speaker runtime is ready.");
            Ok(())
        }
        [operation, directory, fixture] if operation == "--probe" => {
            let runtime = Runtime::from_directory(Path::new(directory))?;
            let engine = SpeakerEngine::open(&runtime)?;
            let pcm = audio::read(Path::new(fixture))?;
            let vector = engine.extractor()?.embed(&pcm[..pcm.len().min(48_000)])?;
            if !vector.iter().any(|value| *value != 0.0)
                || engine.harvest(&pcm, &mut |_| {})?.is_empty()
            {
                return Err(io::Error::other(
                    "Speaker inference returned no speech or embedding.",
                ));
            }
            println!("The local speaker runtime passed the speech fixture.");
            Ok(())
        }
        [operation, directory] if operation == "--job" => run_job(&PathBuf::from(directory)),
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

fn run_live_voice_stream(runtime_directory: &Path) -> io::Result<()> {
    const READY_MAGIC: u32 = u32::MAX;
    const MIN_SAMPLES: usize = 24_000;
    const MAX_SAMPLES: usize = 160_000;
    const MAX_DIMENSION: usize = 4096;

    let runtime = Runtime::from_directory(runtime_directory)?;
    let engine = SpeakerEngine::open(&runtime)?;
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
    let runtime = Runtime::from_directory(&request.runtime)?;
    let engine = SpeakerEngine::open(&runtime)?;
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
