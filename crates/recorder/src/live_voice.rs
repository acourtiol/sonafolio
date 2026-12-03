use crate::live::{CaptionSource, Window, WindowBuilder};
use localscribe_notebook::speaker_hints::SpeakerHint;
use localscribe_speakers::{
    LocalSpeakers,
    profiles::{EMBEDDING_METHOD, VoiceProfileStore},
};
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
};

const RATE: u64 = 16_000;
const MIN_SPEECH: usize = RATE as usize * 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RememberedVoiceStatus {
    Checking,
    Listening,
    NoVoices,
    Unavailable,
}

enum Update {
    Status(RememberedVoiceStatus),
    Hint(SpeakerHint),
}

/// One optional in-memory feed for the meeting track. Invalid or slow voice inference
/// cannot delay capture. Dropping the feed cancels its helper and discards queued speech.
pub(crate) struct LiveVoiceSuggestions {
    windows: WindowBuilder,
    input: SyncSender<Window>,
    output: Receiver<Update>,
    cancelled: Arc<AtomicBool>,
    pub(crate) status: RememberedVoiceStatus,
}

impl LiveVoiceSuggestions {
    pub(crate) fn start(profile_path: PathBuf) -> io::Result<Self> {
        let (input, remote_speech) = mpsc::sync_channel(1);
        let (suggestions, output) = mpsc::sync_channel(4);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        thread::Builder::new()
            .name("localscribe-live-voices".into())
            .spawn(move || {
                let profiles = VoiceProfileStore::new(profile_path);
                let status = match watch(&profiles, remote_speech, &suggestions, &stop) {
                    Ok(status) => status,
                    Err(_) => RememberedVoiceStatus::Unavailable,
                };
                let _ = suggestions.try_send(Update::Status(status));
            })?;
        Ok(Self {
            windows: WindowBuilder::new(CaptionSource::Meeting),
            input,
            output,
            cancelled,
            status: RememberedVoiceStatus::Checking,
        })
    }

    pub(crate) fn push(&mut self, start_sample: u64, pcm: &[i16]) {
        if matches!(
            self.status,
            RememberedVoiceStatus::NoVoices | RememberedVoiceStatus::Unavailable
        ) {
            return;
        }
        let (windows, _) = self.windows.push(start_sample, pcm);
        for window in windows {
            let _ = self.input.try_send(window);
        }
    }

    pub(crate) fn drain(&mut self, mut suggest: impl FnMut(SpeakerHint)) {
        for update in self.output.try_iter() {
            match update {
                Update::Status(status) => self.status = status,
                Update::Hint(hint) => suggest(hint),
            }
        }
    }
}

impl Drop for LiveVoiceSuggestions {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

fn watch(
    profiles: &VoiceProfileStore,
    speech: Receiver<Window>,
    updates: &SyncSender<Update>,
    cancelled: &Arc<AtomicBool>,
) -> io::Result<RememberedVoiceStatus> {
    let has_voices = profiles.load()?.people.iter().any(|person| {
        person
            .voiceprint
            .iter()
            .any(|voice| voice.method == EMBEDDING_METHOD)
    });
    if !has_voices {
        return Ok(RememberedVoiceStatus::NoVoices);
    }
    let local = LocalSpeakers::discover()?;
    let mut helper = None;
    let _ = updates.try_send(Update::Status(RememberedVoiceStatus::Listening));
    while let Ok(window) = speech.recv() {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        let (start, end, samples) = voice_slice(window);
        if samples.len() < MIN_SPEECH {
            continue;
        }
        if helper.is_none() {
            helper = Some(local.live_voice_stream(Arc::clone(cancelled))?);
        }
        let vector = helper
            .as_mut()
            .expect("voice stream started")
            .embed(&samples)?;
        // A voice removed during inference cannot create a new suggestion.
        if !cancelled.load(Ordering::Acquire)
            && let Some(suggestion) = profiles.load()?.suggest(&vector)
        {
            let _ = updates.try_send(Update::Hint(SpeakerHint {
                name: suggestion.person_name,
                source: "Remembered voice suggestion".into(),
                process_id: 0,
                window_handle: 0,
                start_ms: start,
                end_ms: end,
            }));
        }
    }
    Ok(RememberedVoiceStatus::Listening)
}

fn voice_slice(window: Window) -> (u64, u64, Vec<f32>) {
    let overlap = window.emit_after_sample.saturating_sub(window.start_sample) as usize;
    let new_speech = window.samples.get(overlap..).unwrap_or_default();
    let samples = new_speech
        .iter()
        .map(|&sample| f32::from(sample) / 32768.0)
        .collect();
    let start = window.start_sample.max(window.emit_after_sample);
    let end = start.saturating_add(new_speech.len() as u64);
    (
        start.saturating_mul(1000) / RATE,
        end.saturating_mul(1000) / RATE,
        samples,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_from_the_previous_window_is_excluded_from_hint_ranges_and_audio() {
        let mut samples = vec![900; 8_000];
        samples.extend(vec![4_000; 40_000]);
        let (start, end, pcm) = voice_slice(Window {
            source: CaptionSource::Meeting,
            start_sample: 16_000,
            emit_after_sample: 24_000,
            samples,
        });
        assert_eq!((start, end), (1500, 4000));
        assert_eq!(pcm.len(), 40_000);
        assert!(pcm.iter().all(|sample| *sample == 4_000.0 / 32768.0));
    }
}
