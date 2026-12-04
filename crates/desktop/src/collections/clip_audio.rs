use crate::playback::retained_audio_slice;
use rodio::Source;
use sonafolio_notebook::{
    Notebook,
    exports::{PreparedMomentClip, elapsed_stamp, write_prepared_moment_clips},
};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Seek, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use zip::{ZipWriter, write::SimpleFileOptions};

pub(super) fn available(clips: &[PreparedMomentClip]) -> bool {
    clips.iter().any(|clip| {
        let (from, to) = clip.context_bounds();
        from < to && Notebook::open(clip.session_path()).is_ok_and(|book| !book.audio.is_empty())
    })
}

pub(super) fn export(
    clips: &[PreparedMomentClip],
    destination: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()?;
    let destination = parent.join(
        destination
            .file_name()
            .ok_or_else(|| io::Error::other("Choose a clip archive filename."))?,
    );
    if destination.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "An export with this name already exists.",
        ));
    }

    let mut tracks = BTreeMap::<&Path, Vec<PathBuf>>::new();
    for clip in clips {
        check_cancelled(cancelled)?;
        let session = clip.session_path();
        if parent.starts_with(session) || session.canonicalize()? != session {
            return Err(io::Error::other(
                "Choose a destination outside the original notebook folders.",
            ));
        }
        if let std::collections::btree_map::Entry::Vacant(entry) = tracks.entry(session) {
            let book = Notebook::open(session)?;
            if book.id != clip.session_id() {
                return Err(io::Error::other(
                    "A selected notebook changed. Review the clips again.",
                ));
            }
            entry.insert(book.audio);
        }
    }

    let mut file = tempfile::NamedTempFile::new_in(&parent)?;
    let mut archive = ZipWriter::new(file.as_file_mut());
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    archive.start_file("meeting-moments.md", options)?;
    write_prepared_moment_clips(clips, &mut archive, cancelled)?;
    let mut index = String::new();
    for (number, clip) in clips.iter().enumerate() {
        let (from, to) = clip.context_bounds();
        for track in &tracks[clip.session_path()] {
            check_cancelled(cancelled)?;
            if track.parent() != Some(clip.session_path())
                || !fs::symlink_metadata(track)?.file_type().is_file()
            {
                return Err(io::Error::other(
                    "A retained audio track is outside its notebook.",
                ));
            }
            let kind = match track.file_stem().and_then(|name| name.to_str()) {
                Some("local") => "microphone",
                Some("remote") => "meeting",
                _ => continue,
            };
            let Some(source) = retained_audio_slice(
                track,
                Duration::from_millis(from),
                Duration::from_millis(to),
            )?
            else {
                continue;
            };
            let mut wav = tempfile::tempfile()?;
            let duration = write_wav(&mut wav, source, cancelled)?;
            if duration == 0 {
                continue;
            }
            let name = format!("audio/clip-{:03}-{kind}.wav", number + 1);
            archive.start_file(&name, options)?;
            wav.rewind()?;
            io::copy(&mut wav, &mut archive)?;
            let end = from + duration;
            index.push_str(&format!(
                "{name}\t{}\t{}.{:03}\t{}.{:03}\n",
                clip.session_id().replace(['\r', '\n', '\t'], " "),
                elapsed_stamp(from),
                from % 1000,
                elapsed_stamp(end),
                end % 1000,
            ));
        }
    }
    if index.is_empty() {
        return Err(io::Error::other(
            "No retained audio covers the selected time ranges.",
        ));
    }
    archive.start_file("audio-index.txt", options)?;
    archive.write_all(b"File\tMeeting ID\tSource start\tSource end\n")?;
    archive.write_all(index.as_bytes())?;
    archive.finish()?;
    file.as_file().sync_all()?;
    check_cancelled(cancelled)?;
    file.persist_noclobber(destination)
        .map_err(|error| error.error)?;
    Ok(())
}

fn write_wav(
    output: &mut (impl Write + Seek),
    source: impl Source,
    cancelled: &AtomicBool,
) -> io::Result<u64> {
    let sample_rate = source.sample_rate().get();
    let channels = source.channels().get();
    if sample_rate > 384_000 || channels > 32 {
        return Err(io::Error::other(
            "The retained audio format cannot be exported.",
        ));
    }
    let mut writer = hound::WavWriter::new(
        output,
        hound::WavSpec {
            channels,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .map_err(io::Error::other)?;
    for (index, sample) in source.enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        let pcm = (sample * f32::from(i16::MAX)).round() as i16;
        writer.write_sample(pcm).map_err(io::Error::other)?;
    }
    let duration = u64::from(writer.duration()) * 1000 / u64::from(sample_rate);
    writer.finalize().map_err(io::Error::other)?;
    Ok(duration)
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Clip export cancelled.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonafolio_notebook::{
        MomentKind,
        exports::{MomentSelection, prepare_moment_selection},
    };
    use std::io::{Cursor, Read};

    fn meeting(root: &Path, id: &str, track: &str) -> MomentSelection {
        let session = root.join(id);
        fs::create_dir(&session).unwrap();
        fs::write(
            session.join("session.json"),
            serde_json::to_vec(&serde_json::json!({
                "schemaVersion": 4,
                "id": id,
                "endedAtUtc": "2026-12-01T10:01:00Z",
                "durationMs": 60_000
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(session.join("transcript.jsonl"), b"").unwrap();
        let mut wav = hound::WavWriter::create(
            session.join(format!("{track}.wav")),
            hound::WavSpec {
                channels: 1,
                sample_rate: 1_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for frame in 0..60_000 {
            let sample = if (15_000..45_000).contains(&frame) {
                16_384i16
            } else {
                -16_384
            };
            wav.write_sample(sample).unwrap();
        }
        wav.finalize().unwrap();
        Notebook::add_moment(
            &session,
            30_000,
            MomentKind::Decision,
            "Review this decision",
        )
        .unwrap();
        let moment = Notebook::read_annotations(&session)
            .unwrap()
            .entries
            .remove(0);
        MomentSelection {
            session,
            moment_id: moment.id,
        }
    }

    #[test]
    fn exports_only_the_reviewed_ranges_from_multiple_meetings() {
        let root = tempfile::tempdir().unwrap();
        let selected = [
            meeting(root.path(), "first-meeting", "local"),
            meeting(root.path(), "second-meeting", "remote"),
        ];
        let cancel = AtomicBool::new(false);
        let clips = prepare_moment_selection(&selected, &cancel).unwrap();
        assert!(available(&clips));
        assert!(export(&clips, &selected[0].session.join("clips.zip"), &cancel).is_err());
        let output = root.path().join("clips.zip");
        export(&clips, &output, &cancel).unwrap();

        let mut archive = zip::ZipArchive::new(fs::File::open(output).unwrap()).unwrap();
        let mut markdown = String::new();
        archive
            .by_name("meeting-moments.md")
            .unwrap()
            .read_to_string(&mut markdown)
            .unwrap();
        assert!(markdown.contains("first-meeting") && markdown.contains("second-meeting"));
        for name in [
            "audio/clip-001-microphone.wav",
            "audio/clip-002-meeting.wav",
        ] {
            let mut audio = Vec::new();
            archive
                .by_name(name)
                .unwrap()
                .read_to_end(&mut audio)
                .unwrap();
            let mut wav = hound::WavReader::new(Cursor::new(audio)).unwrap();
            assert!((29_999..=30_000).contains(&wav.duration()));
            assert!(wav.samples::<i16>().all(|sample| sample.unwrap() > 0));
        }
        let mut index = String::new();
        archive
            .by_name("audio-index.txt")
            .unwrap()
            .read_to_string(&mut index)
            .unwrap();
        assert!(
            index.contains("first-meeting\t00:00:15.000\t00:00:44.999")
                || index.contains("first-meeting\t00:00:15.000\t00:00:45.000")
        );
        assert_eq!(archive.len(), 4);
    }
}
