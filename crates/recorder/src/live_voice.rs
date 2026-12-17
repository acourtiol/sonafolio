use crate::live::{CaptionSource, Window, WindowBuilder};
use sonafolio_notebook::speaker_hints::SpeakerHint;
use sonafolio_speakers::{
    LocalSpeakers, OnlineSpeakers,
    profiles::{EMBEDDING_METHOD, VoiceProfileStore},
};
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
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

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(untagged)]
pub enum LiveSpeaker {
    Person(u32),
    Known(String),
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveSpeakerSpan {
    pub start_ms: u64,
    pub end_ms: u64,
    pub speaker: LiveSpeaker,
}

pub fn caption_speaker(spans: &[LiveSpeakerSpan], start: u64, end: u64) -> Option<&LiveSpeaker> {
    let duration = end.saturating_sub(start).max(1);
    let first = spans.partition_point(|span| span.end_ms <= start);
    // The recorder publishes sorted, disjoint windows. A single ASR segment
    // can span several of them. Count silence against the majority threshold.
    let mut totals: Vec<(&LiveSpeaker, u64)> = Vec::new();
    for span in spans[first..].iter().take_while(|span| span.start_ms < end) {
        let overlap = end
            .min(span.end_ms)
            .saturating_sub(start.max(span.start_ms));
        let total =
            if let Some((_, total)) = totals.iter_mut().find(|(who, _)| **who == span.speaker) {
                *total += overlap;
                *total
            } else {
                totals.push((&span.speaker, overlap));
                overlap
            };
        if u128::from(total) * 5 >= u128::from(duration) * 3 {
            return Some(&span.speaker);
        }
    }
    None
}

#[derive(Clone)]
pub(crate) struct VoiceConfig {
    pub(crate) profile_path: PathBuf,
    pub(crate) speakers: Option<Arc<Mutex<OnlineSpeakers>>>,
}

pub(crate) enum Update {
    Status(RememberedVoiceStatus),
    Hint(SpeakerHint),
    Speaker(LiveSpeakerSpan),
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
    pub(crate) fn start(config: VoiceConfig) -> io::Result<Self> {
        let windows = if config.speakers.is_some() {
            WindowBuilder::with_max_samples(CaptionSource::Meeting, 3 * RATE as usize)
        } else {
            WindowBuilder::new(CaptionSource::Meeting)
        };
        let (input, remote_speech) = mpsc::sync_channel(1);
        let (suggestions, output) = mpsc::sync_channel(4);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        thread::Builder::new()
            .name("sonafolio-live-voices".into())
            .spawn(move || {
                let profiles = VoiceProfileStore::new(config.profile_path);
                let status = match watch(
                    &profiles,
                    config.speakers.as_deref(),
                    remote_speech,
                    &suggestions,
                    &stop,
                ) {
                    Ok(status) => status,
                    Err(_) => RememberedVoiceStatus::Unavailable,
                };
                let _ = suggestions.try_send(Update::Status(status));
            })?;
        Ok(Self {
            windows,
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

    pub(crate) fn drain(&mut self, mut suggest: impl FnMut(Update)) {
        for update in self.output.try_iter() {
            match update {
                Update::Status(status) => self.status = status,
                update => suggest(update),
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
    speakers: Option<&Mutex<OnlineSpeakers>>,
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
    if !has_voices && speakers.is_none() {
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
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        // Reload after inference so a removed voice cannot create a new suggestion.
        let name = profiles
            .load()?
            .suggest(&vector)
            .map(|person| person.person_name);
        if let Some(speakers) = speakers {
            let speaker = name.map(LiveSpeaker::Known).or_else(|| {
                speakers
                    .lock()
                    .ok()?
                    .classify(vector)
                    .map(LiveSpeaker::Person)
            });
            if let Some(speaker) = speaker {
                let _ = updates.try_send(Update::Speaker(LiveSpeakerSpan {
                    start_ms: start,
                    end_ms: end,
                    speaker,
                }));
            }
        } else if let Some(name) = name {
            let _ = updates.try_send(Update::Hint(SpeakerHint {
                name,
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
    fn long_captions_require_a_majority_across_disjoint_windows() {
        let spans =
            [(0, 3, 1), (3, 5, 2), (5, 8, 1)].map(|(start_ms, end_ms, id)| LiveSpeakerSpan {
                start_ms,
                end_ms,
                speaker: LiveSpeaker::Person(id),
            });
        assert_eq!(
            caption_speaker(&spans, 0, 10),
            Some(&LiveSpeaker::Person(1))
        );
        assert_eq!(caption_speaker(&spans, 0, 11), None);
        assert_eq!(caption_speaker(&spans, 2, 6), None);
        assert_eq!(caption_speaker(&spans, 3, 5), Some(&LiveSpeaker::Person(2)));
        assert_eq!(caption_speaker(&spans, 5, 5), None);
    }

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
