//! Run on a native x86-64 Windows or Linux AMD XDNA2 machine after Sonafolio
//! provisions its recommended FastFlowLM Whisper runtime.
//!
//! cargo run --locked --release -p sonafolio-speech --example benchmark_fastflowlm -- <runtime-root> chat
//! cargo run --locked --release -p sonafolio-speech --example benchmark_fastflowlm -- <runtime-root> embeddings

use sonafolio_speech::managed_runtime::fastflowlm::pilot::{Workload, benchmark};
use std::{io, path::PathBuf, sync::atomic::AtomicBool};

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let root = args.next().map(PathBuf::from);
    let workload = match args.next().as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("chat") => Some(Workload::Chat),
        Some("embeddings") => Some(Workload::Embeddings),
        _ => None,
    };
    let (Some(root), Some(workload), None) = (root, workload, args.next()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Usage: benchmark_fastflowlm <Sonafolio runtime root> <chat|embeddings>",
        ));
    };
    let result = benchmark(&root, workload, &AtomicBool::new(false))?;
    println!(
        "{workload:?}: verified NPU; startup {:.3}s; requests {:.3}s; synthetic quality {}",
        result.startup.as_secs_f64(),
        result.requests.as_secs_f64(),
        if result.quality_passed {
            "passed"
        } else {
            "failed"
        },
    );
    if result.quality_passed {
        Ok(())
    } else {
        Err(io::Error::other(
            "The FastFlowLM synthetic quality check failed.",
        ))
    }
}
