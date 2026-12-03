use crate::{Segment, strip_duplicate_prefix};
use hound::{SampleFormat, WavReader};
use std::io::{self, Read};

const SAMPLE_RATE: usize = 16_000;
const SAMPLES_PER_MILLISECOND: u64 = SAMPLE_RATE as u64 / 1000;
const WINDOW_SAMPLES: usize = 10 * SAMPLE_RATE;
const OVERLAP_SAMPLES: usize = SAMPLE_RATE / 2;
const FINAL_WINDOW_SAMPLES: usize = WINDOW_SAMPLES + 2 * SAMPLE_RATE;

pub(crate) fn transcribe(
    audio: impl Read,
    decode: impl FnMut(&[i16]) -> io::Result<String>,
) -> io::Result<Vec<Segment>> {
    let wav = WavReader::new(audio).map_err(wav_error)?;
    let spec = wav.spec();
    if spec.channels != 1 || spec.sample_rate != SAMPLE_RATE as u32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Parakeet requires a mono 16 kHz WAV file.",
        ));
    }
    match (spec.sample_format, spec.bits_per_sample) {
        (SampleFormat::Int, 16) => decode_windows(wav.into_samples::<i16>(), decode),
        (SampleFormat::Int, bits @ (8 | 24 | 32)) => decode_windows(
            wav.into_samples::<i32>().map(|sample| {
                sample.map(|sample| {
                    if bits > 16 {
                        (sample >> (bits - 16)) as i16
                    } else {
                        (sample << (16 - bits)) as i16
                    }
                })
            }),
            decode,
        ),
        (SampleFormat::Float, 32) => decode_windows(
            wav.into_samples::<f32>()
                .map(|sample| sample.map(|sample| (sample.clamp(-1.0, 1.0) * 32_768.0) as i16)),
            decode,
        ),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unsupported WAV sample format for Parakeet.",
        )),
    }
}

fn decode_windows(
    samples: impl Iterator<Item = hound::Result<i16>>,
    mut decode: impl FnMut(&[i16]) -> io::Result<String>,
) -> io::Result<Vec<Segment>> {
    let mut segments: Vec<Segment> = Vec::new();
    let mut samples = samples.peekable();
    let mut window = Vec::with_capacity(FINAL_WINDOW_SAMPLES);
    let mut start = 0;
    loop {
        let carried = window.len();
        for sample in samples.by_ref().take(FINAL_WINDOW_SAMPLES - carried) {
            window.push(sample.map_err(wav_error)?);
        }
        if window.len() == carried {
            break;
        }
        // Keep a short ending with the preceding context so it can complete a phrase.
        let last = samples.peek().is_none();
        let count = if last { window.len() } else { WINDOW_SAMPLES };
        let end = start + count as u64;
        let mut start_ms = start / SAMPLES_PER_MILLISECOND;
        let end_ms = end.div_ceil(SAMPLES_PER_MILLISECOND);
        let text = decode(&window[..count])?;
        let mut text = text.trim().to_owned();
        if let Some(previous) = segments
            .last()
            .filter(|previous| previous.end_ms > start_ms)
        {
            text = strip_duplicate_prefix(&previous.text, &text, 16);
            start_ms = previous.end_ms;
        }
        if !text.is_empty() && start_ms < end_ms {
            segments.push(Segment {
                text,
                start_ms,
                end_ms,
            });
        }
        if last {
            break;
        }
        start = end - OVERLAP_SAMPLES as u64;
        window.drain(..count - OVERLAP_SAMPLES);
    }
    Ok(segments)
}

fn wav_error(error: hound::Error) -> io::Error {
    match error {
        hound::Error::IoError(error) => error,
        error => io::Error::new(io::ErrorKind::InvalidData, error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_context_without_repeating_words_or_an_overlap_only_tail() {
        let mut results = [
            ("Bonjour À bientôt !", WINDOW_SAMPLES),
            ("à bientôt, everyone.", WINDOW_SAMPLES),
        ]
        .into_iter();
        let segments = decode_windows(
            (0..2 * WINDOW_SAMPLES - OVERLAP_SAMPLES).map(|_| Ok(0)),
            |samples| {
                let (text, size) = results
                    .next()
                    .expect("only fresh samples should be decoded");
                assert_eq!(samples.len(), size);
                Ok(text.into())
            },
        )
        .unwrap();
        assert_eq!(segments.len(), 2);
        assert_eq!((segments[0].start_ms, segments[0].end_ms), (0, 10_000));
        assert_eq!(segments[1].text, "everyone.");
        assert_eq!((segments[1].start_ms, segments[1].end_ms), (10_000, 19_500));
    }

    #[test]
    fn a_short_ending_keeps_the_context_for_its_final_words() {
        let total = 11 * SAMPLE_RATE;
        let segments = decode_windows((0..total).map(|_| Ok(0)), |samples| {
            assert_eq!(samples.len(), total);
            Ok("The whole sentence.".into())
        })
        .unwrap();
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].end_ms, 11_000);
    }
}
