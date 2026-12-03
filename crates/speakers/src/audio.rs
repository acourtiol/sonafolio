use localscribe_speakers::{SAMPLE_RATE, TimeRange};
use std::{fs::File, io, path::Path};
use symphonia::{
    core::{
        codecs::audio::AudioDecoderOptions,
        errors::Error,
        formats::{FormatOptions, probe::Hint},
        io::MediaSourceStream,
        meta::MetadataOptions,
    },
    default::{get_codecs, get_probe},
};

const EMBEDDING_SAMPLE_LIMIT: usize = SAMPLE_RATE as usize * 30;

pub fn read(path: &Path) -> io::Result<Vec<f32>> {
    let mut hint = Hint::new();
    if let Some(ext @ ("wav" | "flac")) = path.extension().and_then(|ext| ext.to_str()) {
        hint.with_extension(ext);
    } else {
        return Err(io::Error::other(
            "Speaker analysis needs retained WAV or FLAC audio.",
        ));
    }
    let input = MediaSourceStream::new(Box::new(File::open(path)?), Default::default());
    let mut format = get_probe()
        .probe(
            &hint,
            input,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(io::Error::other)?;
    let track = format
        .default_track(symphonia::core::formats::TrackType::Audio)
        .ok_or_else(|| io::Error::other("The retained audio has no track."))?;
    let track_id = track.id;
    let codec_params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .ok_or_else(|| io::Error::other("The retained audio has no audio codec parameters."))?;
    let mut decoder = get_codecs()
        .make_audio_decoder(codec_params, &AudioDecoderOptions::default())
        .map_err(io::Error::other)?;
    let mut pcm = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(Error::IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(io::Error::other(error)),
        };
        if packet.track_id != track_id {
            continue;
        }
        let decoded = decoder.decode(&packet).map_err(io::Error::other)?;
        let spec = decoded.spec();
        if spec.rate() != SAMPLE_RATE || spec.channels().count() != 1 {
            return Err(io::Error::other(
                "The retained audio must be mono at 16 kHz.",
            ));
        }
        let mut samples = vec![0.0_f32; decoded.samples_interleaved()];
        decoded.copy_to_slice_interleaved(&mut samples);
        if pcm.len().saturating_add(samples.len()) > i32::MAX as usize {
            return Err(io::Error::other(
                "The retained audio is too long for speaker analysis.",
            ));
        }
        pcm.try_reserve(samples.len()).map_err(io::Error::other)?;
        pcm.extend(samples.iter().map(|sample| {
            if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        }));
    }
    if pcm.is_empty() {
        return Err(io::Error::other(
            "The retained audio is empty or incomplete.",
        ));
    }
    Ok(pcm)
}

pub fn range(pcm: &[f32], time: TimeRange) -> &[f32] {
    let start = sample_index(time.start_ms, pcm.len());
    let end = sample_index(time.end_ms, pcm.len())
        .clamp(start, start.saturating_add(EMBEDDING_SAMPLE_LIMIT));
    &pcm[start..end]
}

pub fn sample_ranges(pcm: &[f32], mut ranges: Vec<TimeRange>) -> Vec<f32> {
    ranges.sort_by_key(|range| (range.start_ms, range.end_ms));
    let mut samples = Vec::new();
    let mut previous_end = 0;
    for mut time in ranges {
        time.start_ms = time.start_ms.max(previous_end);
        let samples_in_range = range(pcm, time);
        let keep = (EMBEDDING_SAMPLE_LIMIT - samples.len()).min(samples_in_range.len());
        samples.extend_from_slice(&samples_in_range[..keep]);
        previous_end = previous_end.max(time.end_ms);
        if samples.len() == EMBEDDING_SAMPLE_LIMIT {
            break;
        }
    }
    samples
}

fn sample_index(time_ms: u64, frames: usize) -> usize {
    (time_ms.saturating_mul(u64::from(SAMPLE_RATE)) / 1000).min(frames as u64) as usize
}
