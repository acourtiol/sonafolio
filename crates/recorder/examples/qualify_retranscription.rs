//! Replay retained audio through the recorder on a temporary copy.
use sonafolio_notebook::Notebook;
use sonafolio_recorder::retranscribe::retranscribe_with_progress;
use sonafolio_speech::{Configuration, Runtime};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let destination = target.join(entry.file_name());
        if kind.is_dir() {
            fs::create_dir(&destination)?;
            copy_tree(&entry.path(), &destination)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), destination)?;
        } else {
            return Err(io::Error::other(
                "The fixture contains a link or special file",
            ));
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [mode, engine, weights, fixture] = args.as_slice() else {
        return Err(io::Error::other(
            "Usage: qualify_retranscription <cpu|metal|coreml|vulkan|rocm|cuda> <whisper executable> <weights> <notebook or FLAC>",
        ));
    };
    let expected = mode
        .to_str()
        .ok_or_else(|| io::Error::other("Invalid backend"))?;
    let runtime = match expected {
        "cpu" => Runtime::WhisperCpp { cpu_only: true },
        "coreml" => Runtime::WhisperCppCoreMl,
        "metal" | "vulkan" | "rocm" | "cuda" => Runtime::WhisperCpp { cpu_only: false },
        _ => return Err(io::Error::other("Unknown backend")),
    };
    let fixture = Path::new(fixture);
    let scratch = tempfile::Builder::new()
        .prefix("sonafolio-replay-")
        .tempdir()?;
    let copy = scratch.path();
    if fixture.is_dir() {
        copy_tree(fixture, copy)?;
    } else {
        fs::copy(fixture, copy.join("local.flac"))?;
        fs::write(
            copy.join("session.json"),
            br#"{"schemaVersion":4,"id":"replay","endedAtUtc":"2026-01-01T00:01:00Z","retainedAudioSources":["Local"],"versions":[],"activeVersion":"v1"}"#,
        )?;
    }
    let config = Configuration {
        executable: PathBuf::from(engine),
        model: PathBuf::from(weights),
        language: None,
        prompt: None,
        runtime,
        fallbacks: Vec::new(),
        timeout: Duration::from_secs(60 * 60),
    };
    let started = Instant::now();
    let result = retranscribe_with_progress(copy, &config, &AtomicBool::new(false), |_| {})?;
    let notebook = Notebook::open_version(copy, &result.version)?;
    if !notebook.backend.eq_ignore_ascii_case(expected) {
        return Err(io::Error::other(format!(
            "Expected {expected} and observed {}",
            notebook.backend
        )));
    }
    let mut previous_start = 0;
    for row in notebook.transcript.iter().filter(|row| !row.marker) {
        if row.timing_unavailable || row.start_ms < previous_start || row.end_ms <= row.start_ms {
            return Err(io::Error::other("Invalid or unordered caption timestamps"));
        }
        previous_start = row.start_ms;
    }
    println!(
        "backend={expected} elapsed_ms={} warning={}",
        started.elapsed().as_millis(),
        result.warning.is_some()
    );
    for source in ["Local", "Remote"] {
        let ends: Vec<_> = notebook
            .transcript
            .iter()
            .filter(|row| row.source == source && !row.marker)
            .map(|row| row.end_ms)
            .collect();
        println!(
            "source={source} segments={} last_caption_ms={}",
            ends.len(),
            ends.into_iter().max().unwrap_or_default()
        );
    }
    Ok(())
}
