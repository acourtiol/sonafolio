use crate::{Configuration, Transcript, whisper_model_identity};

/// Return an empty result for a verified all-zero track without launching a
/// decoder. Keep model identity for the meeting while recording no device or
/// language observation for this track.
pub(crate) fn empty_transcript(config: &Configuration) -> Transcript {
    let (weights_file, model) = whisper_model_identity(&config.model);
    Transcript {
        segments: Vec::new(),
        language: None,
        backend: String::new(),
        initialized_ggml_backend: None,
        weights_file,
        model,
    }
}

/// Only skip decoded digital zero. Energy thresholds can discard quiet answers.
/// Leave unsupported, malformed and empty inputs to the normal validation path.
pub(crate) fn digital_zero(
    input: crate::Input<'_>,
    cancelled: &std::sync::atomic::AtomicBool,
    timeout: std::time::Duration,
) -> std::io::Result<bool> {
    use std::io::Read;
    let reader: Box<dyn Read + '_> = match input {
        crate::Input::File(path) => match std::fs::File::open(path) {
            Ok(file) => Box::new(std::io::BufReader::new(file)),
            Err(_) => return Ok(false),
        },
        crate::Input::Pipe(bytes) => Box::new(&bytes[..]),
    };
    let Ok(mut wav) = hound::WavReader::new(reader) else {
        return Ok(false);
    };
    let spec = wav.spec();
    if spec.channels != 1
        || spec.sample_rate != 16_000
        || spec.bits_per_sample != 16
        || spec.sample_format != hound::SampleFormat::Int
        || wav.duration() == 0
    {
        return Ok(false);
    }
    let started = std::time::Instant::now();
    for (index, sample) in wav.samples::<i16>().enumerate() {
        if index % 16_000 == 0 {
            super::remaining(cancelled, started, timeout)?;
        }
        if !matches!(sample, Ok(0)) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Runtime;
    use std::{path::PathBuf, time::Duration};

    #[test]
    fn short_fixed_language_silence_skips_whisper_but_one_quiet_sample_does_not() {
        let config = Configuration {
            executable: PathBuf::from("nonexistent-whisper-for-silence-test"),
            model: PathBuf::from("ggml-large-v3-turbo-q8_0.bin"),
            language: Some("fr".into()),
            prompt: None,
            runtime: Runtime::WhisperCpp { cpu_only: true },
            fallbacks: vec![],
            timeout: Duration::from_secs(2),
        };
        let mut transcriber = crate::Transcriber::new(&config);
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        for last in [0_i16, 1] {
            let path = tempfile::NamedTempFile::new().unwrap();
            let mut wav = hound::WavWriter::create(
                path.path(),
                hound::WavSpec {
                    channels: 1,
                    sample_rate: 16000,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )
            .unwrap();
            for _ in 0..16000 {
                wav.write_sample(0_i16).unwrap();
            }
            wav.write_sample(last).unwrap();
            wav.finalize().unwrap();
            let result =
                transcriber.transcribe_offline_file(path.path(), &cancelled, false, &mut |_| {});
            if last == 0 {
                assert!(result.unwrap().segments.is_empty());
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn skipped_track_keeps_model_identity_without_claiming_device_execution() {
        let config = Configuration {
            executable: PathBuf::from("whisper-cli"),
            model: PathBuf::from("ggml-large-v3-turbo-q8_0.bin"),
            language: None,
            prompt: None,
            runtime: Runtime::WhisperCpp { cpu_only: false },
            fallbacks: Vec::new(),
            timeout: Duration::from_secs(5),
        };
        let empty = empty_transcript(&config);
        assert!(empty.segments.is_empty());
        assert_eq!(empty.weights_file, "ggml-large-v3-turbo-q8_0.bin");
        assert_eq!(empty.model, "large-v3-turbo");
        assert!(empty.backend.is_empty());
        assert!(empty.initialized_ggml_backend.is_none());
        assert!(empty.language.is_none());
    }
}
