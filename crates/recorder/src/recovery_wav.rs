//! Repair app-owned, interrupted Hound WAV files written by the recording stage.
//!
//! The recording writer emits exactly the canonical 44-byte RIFF/PCM header followed by
//! mono signed-16 samples. Periodic Hound flushes checkpoint the header, so after interruption
//! the RIFF sizes can lag bytes already written to the file. This helper trusts only that exact
//! staging layout and treats complete physical bytes after the data header as samples. A final
//! single byte is ignored as a torn sample. General-purpose WAV files, extended headers and
//! additional RIFF chunks are deliberately unsupported.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

const HEADER_LEN: u64 = 44;
const SAMPLE_RATE: u32 = 16_000;
const BYTES_PER_SAMPLE: u64 = 2;
const MAX_RIFF_DATA: u64 = u32::MAX as u64 - 36;

/// Copy a staged recording WAV into a new, repaired WAV and return its recovered mono frames.
///
/// `destination` must not exist. The source is never modified. The source must have Hound's
/// canonical RIFF PCM layout for 16 kHz, mono, signed-16 audio; this is intentionally narrower
/// than the set of WAV files accepted by normal media import.
pub(crate) fn repair_stage_wav(source: &Path, destination: &Path) -> io::Result<u64> {
    let source_kind = fs::symlink_metadata(source)?;
    if !source_kind.file_type().is_file() {
        return Err(invalid("Staged audio is not a regular file."));
    }

    let mut input = File::open(source)?;
    let file_len = input.metadata()?.len();
    if file_len < HEADER_LEN {
        return Err(invalid("Staged WAV header is incomplete."));
    }

    let mut header = [0u8; HEADER_LEN as usize];
    input.read_exact(&mut header)?;
    validate_header(&header)?;

    let physical_data_len = file_len - HEADER_LEN;
    let complete_data_len = physical_data_len & !(BYTES_PER_SAMPLE - 1);
    if complete_data_len > MAX_RIFF_DATA {
        return Err(invalid("Staged WAV exceeds the RIFF size limit."));
    }

    let frames = complete_data_len / BYTES_PER_SAMPLE;
    let mut repaired_header = header;
    write_u32(&mut repaired_header[4..8], (36 + complete_data_len) as u32);
    write_u32(&mut repaired_header[40..44], complete_data_len as u32);

    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    let write_result = (|| {
        output.write_all(&repaired_header)?;
        input.seek(SeekFrom::Start(HEADER_LEN))?;
        let copied = io::copy(&mut input.take(complete_data_len), &mut output)?;
        if copied != complete_data_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Staged WAV changed while it was being repaired.",
            ));
        }
        output.sync_all()?;
        Ok(frames)
    })();
    drop(output);
    if write_result.is_err() {
        let _ = fs::remove_file(destination);
    }
    write_result
}

fn validate_header(header: &[u8; HEADER_LEN as usize]) -> io::Result<()> {
    if &header[0..4] != b"RIFF"
        || &header[8..12] != b"WAVE"
        || &header[12..16] != b"fmt "
        || read_u32(&header[16..20]) != 16
        || read_u16(&header[20..22]) != 1
        || read_u16(&header[22..24]) != 1
        || read_u32(&header[24..28]) != SAMPLE_RATE
        || read_u32(&header[28..32]) != SAMPLE_RATE * BYTES_PER_SAMPLE as u32
        || read_u16(&header[32..34]) != BYTES_PER_SAMPLE as u16
        || read_u16(&header[34..36]) != 16
        || &header[36..40] != b"data"
    {
        return Err(invalid(
            "Staged WAV does not match the supported 16 kHz mono PCM format.",
        ));
    }

    let checkpoint_data_len = read_u32(&header[40..44]);
    let riff_len = read_u32(&header[4..8]);
    // Hound writes two zero placeholders before the first successful flush.
    let unflushed_header = riff_len == 0 && checkpoint_data_len == 0;
    if !checkpoint_data_len.is_multiple_of(BYTES_PER_SAMPLE as u32)
        || (!unflushed_header && riff_len != checkpoint_data_len.saturating_add(36))
    {
        return Err(invalid(
            "Staged WAV has inconsistent RIFF checkpoint sizes.",
        ));
    }
    Ok(())
}

fn read_u16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}

fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn write_u32(bytes: &mut [u8], value: u32) {
    bytes.copy_from_slice(&value.to_le_bytes());
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
    use std::{fs, io::Cursor};

    fn wav(samples: &[i16]) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        let mut writer = WavWriter::new(
            &mut bytes,
            WavSpec {
                channels: 1,
                sample_rate: SAMPLE_RATE,
                bits_per_sample: 16,
                sample_format: SampleFormat::Int,
            },
        )
        .unwrap();
        for &sample in samples {
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();
        bytes.into_inner()
    }

    fn repaired_samples(path: &Path) -> Vec<i16> {
        WavReader::open(path)
            .unwrap()
            .samples::<i16>()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn repairs_stale_checkpoint_keeps_complete_tail_and_ignores_torn_sample() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.wav");
        let destination = dir.path().join("repaired.wav");
        let mut bytes = wav(&[11, -22]);
        // Simulate samples flushed after Hound's last header checkpoint and one torn byte.
        bytes.extend_from_slice(&33i16.to_le_bytes());
        bytes.extend_from_slice(&(-44i16).to_le_bytes());
        bytes.extend_from_slice(&[0x55]);
        fs::write(&source, &bytes).unwrap();

        assert_eq!(repair_stage_wav(&source, &destination).unwrap(), 4);
        assert_eq!(fs::read(&source).unwrap(), bytes);
        assert_eq!(repaired_samples(&destination), [11, -22, 33, -44]);
        let repaired = fs::read(destination).unwrap();
        assert_eq!(read_u32(&repaired[4..8]), 44);
        assert_eq!(read_u32(&repaired[40..44]), 8);
    }

    #[test]
    fn accepts_initial_zero_checkpoint_and_empty_or_partial_sample_data() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.wav");
        let destination = dir.path().join("repaired.wav");

        let mut bytes = wav(&[]);
        // Before the first flush, Hound leaves both size placeholders at zero.
        write_u32(&mut bytes[4..8], 0);
        bytes.extend_from_slice(&[7i16.to_le_bytes(), (-8i16).to_le_bytes()].concat());
        fs::write(&source, &bytes).unwrap();
        assert_eq!(repair_stage_wav(&source, &destination).unwrap(), 2);
        assert_eq!(repaired_samples(&destination), [7, -8]);

        fs::write(&source, wav(&[])).unwrap();
        fs::remove_file(&destination).unwrap();
        assert_eq!(repair_stage_wav(&source, &destination).unwrap(), 0);
        assert!(repaired_samples(&destination).is_empty());

        let mut partial = wav(&[]);
        partial.push(0x7f);
        fs::write(&source, partial).unwrap();
        fs::remove_file(&destination).unwrap();
        assert_eq!(repair_stage_wav(&source, &destination).unwrap(), 0);
        assert!(repaired_samples(&destination).is_empty());
    }

    #[test]
    fn uses_actual_audio_when_the_checkpoint_declares_more_frames() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.wav");
        let destination = dir.path().join("repaired.wav");
        let mut bytes = wav(&[11, 22, 33]);
        bytes.truncate(49);
        fs::write(&source, &bytes).unwrap();
        assert_eq!(repair_stage_wav(&source, &destination).unwrap(), 2);
        assert_eq!(repaired_samples(&destination), [11, 22]);
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }

    #[test]
    fn rejects_incomplete_headers_unsupported_layouts_and_riff_trailers() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.wav");
        let destination = dir.path().join("repaired.wav");

        let mut incomplete = wav(&[1]);
        incomplete.truncate(43);
        fs::write(&source, incomplete).unwrap();
        assert_eq!(
            repair_stage_wav(&source, &destination).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        for mutate in [
            (22, 2u16),  // stereo
            (20, 3u16),  // IEEE float
            (34, 24u16), // wider samples
        ] {
            let mut unsupported = wav(&[1]);
            unsupported[mutate.0..mutate.0 + 2].copy_from_slice(&mutate.1.to_le_bytes());
            fs::write(&source, unsupported).unwrap();
            assert_eq!(
                repair_stage_wav(&source, &destination).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert!(!destination.exists());
        }

        let mut unsupported_rate = wav(&[1]);
        write_u32(&mut unsupported_rate[24..28], 48_000);
        fs::write(&source, unsupported_rate).unwrap();
        assert_eq!(
            repair_stage_wav(&source, &destination).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(!destination.exists());

        let mut trailer = wav(&[1]);
        trailer.extend_from_slice(b"JUNK");
        trailer.extend_from_slice(&4u32.to_le_bytes());
        trailer.extend_from_slice(b"tail");
        let trailer_riff_size = (trailer.len() - 8) as u32;
        write_u32(&mut trailer[4..8], trailer_riff_size);
        fs::write(&source, trailer).unwrap();
        assert_eq!(
            repair_stage_wav(&source, &destination).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(!destination.exists());
    }

    #[test]
    fn refuses_to_replace_an_existing_destination() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.wav");
        let destination = dir.path().join("repaired.wav");
        fs::write(&source, wav(&[1])).unwrap();
        fs::write(&destination, b"keep me").unwrap();

        assert_eq!(
            repair_stage_wav(&source, &destination).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(destination).unwrap(), b"keep me");
    }
}
