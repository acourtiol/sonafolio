//! Bounded-memory lossless encoding for retained mono meeting audio.

use flacenc::{
    bitsink::ByteSink,
    component::{BitRepr, StreamInfo},
    config::Encoder,
    encode_fixed_size_frame,
    error::Verify,
    source::{Context, Fill, FrameBuf},
};
use hound::{SampleFormat, WavReader};
use std::{
    io::{self, Seek, SeekFrom, Write},
    path::Path,
};
use tempfile::Builder;

const SAMPLE_RATE: u32 = 16_000;
const BITS_PER_SAMPLE: usize = 16;
const BLOCK_SIZE: usize = 4096;
const STREAMINFO_OFFSET: u64 = 8;
pub(crate) const TEMP_FILE_PREFIX: &str = ".localscribe-flac-";

/// Encodes complete mono 16 kHz signed 16-bit PCM WAV into FLAC.
///
/// The encoder holds one FLAC block at a time. It writes into a temporary file beside
/// `destination`, patches the final STREAMINFO (including sample count and MD5), syncs it,
/// then publishes with no-replace semantics. The source is never modified.
pub(crate) fn encode_wav(source: &Path, destination: &Path) -> io::Result<()> {
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temporary = Builder::new()
        .prefix(TEMP_FILE_PREFIX)
        .tempfile_in(parent)?;
    let output = temporary.as_file_mut();

    let encoder = Encoder::default().into_verified().map_err(|error| {
        io::Error::other(format!("Invalid FLAC encoder configuration: {error:?}"))
    })?;
    let mut reader = WavReader::open(source).map_err(io::Error::other)?;
    let spec = reader.spec();
    if spec.channels != 1
        || spec.sample_rate != SAMPLE_RATE
        || spec.bits_per_sample != BITS_PER_SAMPLE as u16
        || spec.sample_format != SampleFormat::Int
    {
        return Err(invalid_wav("Expected mono 16 kHz signed 16-bit PCM WAV."));
    }

    let mut stream_info =
        StreamInfo::new(SAMPLE_RATE as usize, 1, BITS_PER_SAMPLE).map_err(|error| {
            io::Error::other(format!("Could not initialize FLAC STREAMINFO: {error}"))
        })?;
    let mut context = Context::new(BITS_PER_SAMPLE, 1);
    let mut frame_buffer = FrameBuf::with_size(1, BLOCK_SIZE).map_err(|error| {
        io::Error::other(format!("Could not initialize FLAC frame buffer: {error}"))
    })?;
    let mut samples = Vec::with_capacity(BLOCK_SIZE);

    output.write_all(b"fLaC")?;
    // One final STREAMINFO metadata block (type 0, payload length 34). The contents are
    // replaced after the stream has been encoded and its exact statistics are known.
    output.write_all(&[0x80, 0x00, 0x00, 0x22])?;
    output.write_all(&[0; 34])?;

    let mut frame_number = 0usize;
    let mut previous_block_size = None;
    let mut regular_min_block_size = None;
    let mut source_samples = reader.samples::<i16>();
    loop {
        samples.clear();
        while samples.len() < BLOCK_SIZE {
            match source_samples.next() {
                Some(Ok(sample)) => samples.push(i32::from(sample)),
                Some(Err(error)) => return Err(io::Error::other(error)),
                None => break,
            }
        }
        if samples.is_empty() {
            break;
        }

        if frame_number >= (1usize << 31) {
            return Err(invalid_wav(
                "WAV is too long for FLAC fixed-block frame numbering.",
            ));
        }
        frame_buffer
            .fill_interleaved(&samples)
            .map_err(|error| io::Error::other(format!("Could not load WAV samples: {error}")))?;
        let frame = encode_fixed_size_frame(&encoder, &frame_buffer, frame_number, &stream_info)
            .map_err(|error| io::Error::other(format!("Could not encode FLAC frame: {error}")))?;
        let mut frame_sink = ByteSink::new();
        frame.write(&mut frame_sink).map_err(|error| {
            io::Error::other(format!("Could not serialize FLAC frame: {error:?}"))
        })?;
        output.write_all(frame_sink.as_slice())?;

        if let Some(previous) = previous_block_size {
            regular_min_block_size = Some(
                regular_min_block_size.map_or(previous, |minimum: usize| minimum.min(previous)),
            );
        }
        previous_block_size = Some(frame.block_size());
        stream_info.update_frame_info(&frame);
        context.fill_interleaved(&samples).map_err(|error| {
            io::Error::other(format!("Could not update FLAC stream digest: {error}"))
        })?;
        frame_number += 1;
    }

    if frame_number == 0 {
        // STREAMINFO block-size fields are required even when a stream has no frames.
        stream_info
            .set_block_sizes(16, 16)
            .map_err(|error| io::Error::other(format!("Could not finalize empty FLAC: {error}")))?;
        stream_info
            .set_frame_sizes(0, 0)
            .map_err(|error| io::Error::other(format!("Could not finalize empty FLAC: {error}")))?;
    } else {
        // STREAMINFO's minimum excludes the final block. A short final frame may be under 16
        // samples, but both metadata bounds must stay >=16. With one frame, use its size as the
        // nominal fixed block size (or 16 for a sub-16 final frame).
        let maximum = stream_info.max_block_size().max(16);
        let minimum = regular_min_block_size.unwrap_or(maximum).max(16);
        stream_info
            .set_block_sizes(minimum, maximum)
            .map_err(|error| {
                io::Error::other(format!("Could not finalize FLAC block sizes: {error}"))
            })?;
    }
    stream_info.set_total_samples(context.total_samples());
    stream_info.set_md5_digest(&context.md5_digest());

    let mut info_sink = ByteSink::new();
    stream_info.write(&mut info_sink).map_err(|error| {
        io::Error::other(format!("Could not serialize FLAC STREAMINFO: {error:?}"))
    })?;
    if info_sink.as_slice().len() != 34 {
        return Err(io::Error::other(
            "FLAC STREAMINFO serializer returned an unexpected length.",
        ));
    }
    output.seek(SeekFrom::Start(STREAMINFO_OFFSET))?;
    output.write_all(info_sink.as_slice())?;
    output.sync_all()?;

    temporary
        .persist_noclobber(destination)
        .map(|_| ())
        .map_err(|error| error.error)
}

fn invalid_wav(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hound::{WavSpec, WavWriter};
    use std::fs::{self, File};
    use symphonia::{
        core::{
            codecs::audio::AudioDecoderOptions,
            errors::Error as SymphoniaError,
            formats::{FormatOptions, probe::Hint},
            io::MediaSourceStream,
            meta::MetadataOptions,
        },
        default::{get_codecs, get_probe},
    };
    use tempfile::tempdir;

    fn write_wav(path: &Path, samples: &[i16]) {
        let mut writer = WavWriter::create(
            path,
            WavSpec {
                channels: 1,
                sample_rate: SAMPLE_RATE,
                bits_per_sample: BITS_PER_SAMPLE as u16,
                sample_format: SampleFormat::Int,
            },
        )
        .unwrap();
        for sample in samples {
            writer.write_sample(*sample).unwrap();
        }
        writer.finalize().unwrap();
    }

    fn decode_flac(path: &Path) -> io::Result<Vec<i16>> {
        let source = File::open(path)?;
        let stream = MediaSourceStream::new(Box::new(source), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("flac");
        let mut format = get_probe()
            .probe(
                &hint,
                stream,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|error| io::Error::other(format!("Symphonia FLAC probe failed: {error:?}")))?;
        let track = format
            .default_track(symphonia::core::formats::TrackType::Audio)
            .ok_or_else(|| invalid_wav("Decoded FLAC has no audio track."))?;
        let track_id = track.id;
        let codec_params = track
            .codec_params
            .as_ref()
            .and_then(|params| params.audio())
            .ok_or_else(|| invalid_wav("Decoded FLAC has no audio codec parameters."))?;
        let mut decoder = get_codecs()
            .make_audio_decoder(codec_params, &AudioDecoderOptions::default())
            .map_err(|error| {
                io::Error::other(format!("Symphonia FLAC decoder setup failed: {error:?}"))
            })?;
        let mut output = Vec::new();
        loop {
            let packet = match format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                Err(SymphoniaError::IoError(error))
                    if error.kind() == io::ErrorKind::UnexpectedEof =>
                {
                    break;
                }
                Err(error) => {
                    return Err(io::Error::other(format!(
                        "Symphonia packet read failed: {error:?}"
                    )));
                }
            };
            if packet.track_id != track_id {
                continue;
            }
            let decoded = decoder.decode(&packet).map_err(|error| {
                io::Error::other(format!("Symphonia FLAC decode failed: {error:?}"))
            })?;
            let mut samples = vec![0_i16; decoded.samples_interleaved()];
            decoded.copy_to_slice_interleaved(&mut samples);
            output.extend_from_slice(&samples);
        }
        Ok(output)
    }

    fn round_trip(samples: &[i16]) {
        let directory = tempdir().unwrap();
        let wav = directory.path().join("source.wav");
        let flac = directory.path().join("output.flac");
        write_wav(&wav, samples);
        let source_before = fs::read(&wav).unwrap();

        encode_wav(&wav, &flac).unwrap();

        assert_eq!(fs::read(&wav).unwrap(), source_before);
        let bytes = fs::read(&flac).unwrap();
        assert_eq!(&bytes[..4], b"fLaC");
        assert_eq!(&bytes[4..8], &[0x80, 0x00, 0x00, 0x22]);
        let total_samples = (u64::from(bytes[21] & 0x0f) << 32)
            | u64::from(u32::from_be_bytes(bytes[22..26].try_into().unwrap()));
        assert_eq!(total_samples, samples.len() as u64);
        let mut context = Context::new(BITS_PER_SAMPLE, 1);
        context
            .fill_interleaved(&samples.iter().copied().map(i32::from).collect::<Vec<_>>())
            .unwrap();
        assert_eq!(&bytes[26..42], &context.md5_digest());
        if samples.len() < 16 {
            // Symphonia rejects the FLAC-spec final-frame exception for a block under 16
            // samples. Check its exact count and MD5 here; reference ffmpeg is cross-checked
            // during local verification.
            assert!(u16::from_be_bytes(bytes[8..10].try_into().unwrap()) >= 16);
            assert!(u16::from_be_bytes(bytes[10..12].try_into().unwrap()) >= 16);
        } else {
            assert_eq!(decode_flac(&flac).unwrap(), samples);
        }
        if samples.is_empty() {
            let bytes = fs::read(&flac).unwrap();
            assert_eq!(
                &bytes[26..42],
                &[
                    0xd4, 0x1d, 0x8c, 0xd9, 0x8f, 0x00, 0xb2, 0x04, 0xe9, 0x80, 0x09, 0x98, 0xec,
                    0xf8, 0x42, 0x7e,
                ]
            );
        }
    }

    #[test]
    fn writes_valid_empty_streaminfo_and_empty_audio_digest() {
        round_trip(&[]);
    }

    #[test]
    fn round_trips_tiny_and_partial_blocks_sample_exactly() {
        round_trip(&[0]);
        round_trip(&[-32768, -1, 0, 1, 32767]);
        round_trip(
            &(0..BLOCK_SIZE + 19)
                .map(|i| (i as i16).wrapping_mul(71))
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn streams_large_inputs_in_blocks_and_preserves_every_sample() {
        let samples = (0..1_000_003usize)
            .map(|index| ((index.wrapping_mul(7919) ^ (index >> 3)) as i16).wrapping_add(17))
            .collect::<Vec<_>>();
        round_trip(&samples);
    }

    #[test]
    fn encoding_failure_and_existing_destination_do_not_publish_over_or_mutate_source() {
        let directory = tempdir().unwrap();
        let wav = directory.path().join("source.wav");
        let invalid = directory.path().join("invalid.wav");
        let destination = directory.path().join("output.flac");
        let original = b"not a WAV";
        fs::write(&invalid, original).unwrap();
        assert!(encode_wav(&invalid, &destination).is_err());
        assert!(!destination.exists());
        assert_eq!(fs::read(&invalid).unwrap(), original);

        write_wav(&wav, &[12, -34]);
        fs::write(&destination, b"preexisting").unwrap();
        assert!(encode_wav(&wav, &destination).is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"preexisting");
    }

    #[test]
    fn rejects_noncanonical_wav_layout() {
        let directory = tempdir().unwrap();
        let wav = directory.path().join("stereo.wav");
        let destination = directory.path().join("output.flac");
        let mut writer = WavWriter::create(
            &wav,
            WavSpec {
                channels: 2,
                sample_rate: SAMPLE_RATE,
                bits_per_sample: BITS_PER_SAMPLE as u16,
                sample_format: SampleFormat::Int,
            },
        )
        .unwrap();
        writer.write_sample(1i16).unwrap();
        writer.write_sample(2i16).unwrap();
        writer.finalize().unwrap();

        let error = encode_wav(&wav, &destination).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!destination.exists());
    }
}
