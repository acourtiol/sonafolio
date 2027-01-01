//! Bounded, best-effort live captions over retained recording audio.
//!
//! Capture-side `push` only performs small-window energy checks and nonblocking job
//! submission. A single worker owns the selected speech runtime, so the two source
//! tracks remain separate without launching competing model processes.

use hound::{SampleFormat, WavSpec, WavWriter};
use sonafolio_speech::quiet::{FRAME_SAMPLES, QuietSpeech, VOICE_RMS, rms};
use sonafolio_speech::{Configuration, Runtime, Transcriber, Transcript, strip_duplicate_prefix};
use std::{
    collections::VecDeque,
    io::{self, Cursor, Seek, Write},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const SAMPLE_RATE: u64 = 16_000;
const PRE_ROLL_SAMPLES: usize = 4_000; // 250 ms
const SILENCE_CLOSE_SAMPLES: usize = 9_600; // 600 ms
const TAIL_SAMPLES: usize = 3_200; // 200 ms
const MIN_VOICED_SAMPLES: usize = 3_200; // 200 ms
const MAX_WINDOW_SAMPLES: usize = 8 * SAMPLE_RATE as usize;
// WindowBuilder evaluates 100 ms frames, so an emitted window can overshoot by one frame.
const MAX_QUEUED_WINDOW_SAMPLES: usize = MAX_WINDOW_SAMPLES + FRAME_SAMPLES;
const CONTEXT_OVERLAP_SAMPLES: usize = 8_000; // 500 ms
const JOB_QUEUE_CAPACITY: usize = 4;
// Transcript-only cannot spill plaintext audio to the recording directory. Keep
// up to 32 MiB of bounded PCM windows in memory instead.
const MAX_TRANSCRIPT_QUEUE_BYTES: usize = 32 * 1024 * 1024;
const TRANSCRIPT_QUEUE_CAPACITY: usize =
    MAX_TRANSCRIPT_QUEUE_BYTES / (MAX_QUEUED_WINDOW_SAMPLES * std::mem::size_of::<i16>());
const SNAPSHOT_CAPTIONS: usize = 32;
const MAX_TRACK_CAPTIONS: usize = 20_000;
const MAX_TRACK_TEXT_BYTES: usize = 16 * 1024 * 1024;
const MAX_CAPTION_TEXT_BYTES: usize = 16 * 1024;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(4);
const DRAIN_POLL: Duration = Duration::from_millis(50);
const MAX_WINDOW_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_TRANSCRIPT_WINDOW_TIMEOUT: Duration = Duration::from_secs(60);
const TRANSCRIPT_STALL_TIMEOUT: Duration = Duration::from_secs(65);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionSource {
    Microphone,
    Meeting,
}

impl CaptionSource {
    const fn index(self) -> usize {
        match self {
            Self::Microphone => 0,
            Self::Meeting => 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caption {
    pub source: CaptionSource,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub language: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionStatus {
    Listening,
    Paused,
    Stopped,
    Degraded,
}

#[derive(Clone, Debug)]
pub struct CaptionSnapshot {
    pub status: CaptionStatus,
    /// A bounded tail for the live display, ordered by absolute session time.
    pub captions: Vec<Caption>,
    /// Windows lost to queue pressure or an inference deadline.
    pub dropped_windows: u64,
    pub pending_windows: usize,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct CaptionTrack {
    /// False means live transcription missed part of this source.
    pub complete: bool,
    pub checked_audio_coverage: bool,
    pub captions: Vec<Caption>,
    pub backend: String,
    pub weights_file: Option<String>,
    pub model: String,
    pub language: Option<String>,
}

/// A producer attached to the live capture loop. Cloning the feed is safe for UI use.
#[derive(Clone)]
pub struct LiveFeed {
    state: Arc<Mutex<LiveState>>,
}

impl LiveFeed {
    pub(crate) fn status(&self) -> CaptionStatus {
        lock(&self.state).status
    }

    pub(crate) fn pending_windows(&self) -> usize {
        lock(&self.state).pending.iter().sum()
    }

    pub fn snapshot(&self) -> CaptionSnapshot {
        let state = lock(&self.state);
        let mut captions = state.recent.iter().cloned().collect::<Vec<_>>();
        captions.sort_by_key(caption_order);
        CaptionSnapshot {
            status: state.status,
            captions,
            dropped_windows: state.dropped_windows,
            pending_windows: state.pending.iter().sum(),
            last_error: state.last_error.clone(),
        }
    }

    /// Advance each source independently so a late segment on one track is never skipped.
    pub(crate) fn page(&self, mut cursor: [usize; 2]) -> (Vec<Caption>, [usize; 2]) {
        let state = lock(&self.state);
        let mut rows = Vec::new();
        let mut bytes = 0;
        while rows.len() < 48 {
            let Some((source, row)) = cursor
                .iter()
                .enumerate()
                .filter_map(|(source, &index)| {
                    state.tracks[source]
                        .captions
                        .get(index)
                        .map(|row| (source, row))
                })
                .min_by_key(|(_, row)| caption_order(row))
            else {
                break;
            };
            bytes += row.text.len();
            if bytes > 32 * 1024 {
                break;
            }
            cursor[source] += 1;
            rows.push(row.clone());
        }
        (rows, cursor)
    }

    pub(crate) fn latest(&self) -> (CaptionStatus, Option<Caption>) {
        let state = lock(&self.state);
        let caption = state
            .recent
            .iter()
            .max_by_key(|caption| caption_order(caption));
        (state.status, caption.cloned())
    }
}

fn caption_order(caption: &Caption) -> (u64, u64, usize) {
    (caption.start_ms, caption.end_ms, caption.source.index())
}

/// Live transcription coordinator. Input windowing runs on `push`; model work is isolated
/// to one bounded queue and worker thread.
pub struct LiveCaptions {
    sender: Option<SyncSender<Window>>,
    builders: [WindowBuilder; 2],
    worker: Option<JoinHandle<()>>,
    done: Receiver<()>,
    cancelled: Arc<AtomicBool>,
    state: Arc<Mutex<LiveState>>,
    transcript_only: bool,
}

impl LiveCaptions {
    pub(crate) fn has_backlog(&self) -> bool {
        lock(&self.state).pending.iter().sum::<usize>() > 1
    }

    pub fn start(config: Configuration) -> io::Result<(Self, LiveFeed)> {
        Self::start_mode(config, false)
    }

    pub fn start_without_audio(config: Configuration) -> io::Result<(Self, LiveFeed)> {
        Self::start_mode(config, true)
    }

    fn start_mode(
        mut config: Configuration,
        transcript_only: bool,
    ) -> io::Result<(Self, LiveFeed)> {
        let (capacity, timeout) = if transcript_only {
            (TRANSCRIPT_QUEUE_CAPACITY, MAX_TRANSCRIPT_WINDOW_TIMEOUT)
        } else {
            (JOB_QUEUE_CAPACITY, MAX_WINDOW_TIMEOUT)
        };
        config.timeout = config.timeout.min(timeout);
        let state = Arc::new(Mutex::new(LiveState::new(&config)));
        let cancelled = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::sync_channel(capacity);
        let (done_sender, done) = mpsc::channel();
        let worker_state = Arc::clone(&state);
        let worker_cancelled = Arc::clone(&cancelled);
        let worker = thread::Builder::new()
            .name("sonafolio-live-transcription".into())
            .spawn(move || {
                transcription_worker(
                    config,
                    receiver,
                    worker_state,
                    worker_cancelled,
                    transcript_only,
                );
                let _ = done_sender.send(());
            })?;
        let feed = LiveFeed {
            state: Arc::clone(&state),
        };
        Ok((
            Self {
                sender: Some(sender),
                builders: [
                    WindowBuilder::captions(CaptionSource::Microphone),
                    WindowBuilder::captions(CaptionSource::Meeting),
                ],
                worker: Some(worker),
                done,
                cancelled,
                state,
                transcript_only,
            },
            feed,
        ))
    }

    /// Supply mono 16 kHz PCM at its absolute source sample offset. This does not wait
    /// for transcription; a full inference queue drops that window and marks its track
    /// incomplete. Transcript-only mode keeps up to 32 MiB of queued PCM in memory.
    pub fn push(&mut self, source: CaptionSource, start_sample: u64, pcm: &[i16]) {
        if pcm.is_empty() || self.cancelled.load(Ordering::Relaxed) {
            return;
        }
        {
            let mut state = lock(&self.state);
            if state.status != CaptionStatus::Degraded {
                state.status = CaptionStatus::Listening;
            }
        }
        // A buggy or unusually large producer call must not create an unbounded
        // temporary vector of windows before the bounded job queue can apply pressure.
        for (index, chunk) in pcm.chunks(MAX_WINDOW_SAMPLES).enumerate() {
            let chunk_start = start_sample.saturating_add((index * MAX_WINDOW_SAMPLES) as u64);
            let (windows, discontinuity) = self.builders[source.index()].push(chunk_start, chunk);
            if discontinuity {
                mark_incomplete(
                    &self.state,
                    source,
                    "A live audio span was discontinuous.",
                    false,
                );
            }
            self.submit(windows, None);
        }
    }

    /// End pending utterances, as on pause, and reset lead-in buffers before capture resumes.
    pub fn flush(&mut self) {
        let mut windows = Vec::new();
        for builder in &mut self.builders {
            windows.extend(builder.flush());
        }
        self.submit(windows, None);
        let mut state = lock(&self.state);
        if state.status != CaptionStatus::Degraded {
            state.status = CaptionStatus::Paused;
        }
    }

    /// Flush one source boundary without pausing the other caption source. Used for an explicit
    /// microphone mute while meeting audio remains live; the next microphone packet begins a fresh
    /// window sequence at its absolute sample offset.
    pub fn flush_source(&mut self, source: CaptionSource) {
        let windows = self.builders[source.index()].flush();
        self.submit(windows, None);
    }

    pub(crate) fn checkpoint(&self, cursor: [usize; 2]) -> [CaptionTrack; 2] {
        let state = lock(&self.state);
        std::array::from_fn(|index| {
            let track = &state.tracks[index];
            CaptionTrack {
                complete: track.complete,
                checked_audio_coverage: false,
                captions: track.captions[cursor[index]..].to_vec(),
                backend: track.backend.clone(),
                weights_file: track.weights_file.clone(),
                model: track.model.clone(),
                language: track.language.clone(),
            }
        })
    }

    /// Flush the last utterances. Live preview drains briefly before allowing a
    /// fallback pass. Transcript-only jobs finish the bounded queue while it makes progress.
    pub fn finish(mut self, cancelled: &AtomicBool) -> [CaptionTrack; 2] {
        if cancelled.load(Ordering::Relaxed) {
            self.cancelled.store(true, Ordering::Relaxed);
            mark_all_incomplete(&self.state, "Live transcription was cancelled.");
        } else {
            let mut windows = Vec::new();
            for builder in &mut self.builders {
                windows.extend(builder.flush());
            }
            self.submit(windows, self.transcript_only.then_some(cancelled));
        }
        if self.transcript_only {
            for builder in &self.builders {
                if builder.omitted_signal {
                    mark_incomplete(
                        &self.state,
                        builder.source,
                        "Some audio did not reach transcription.",
                        false,
                    );
                }
            }
        }
        self.sender.take(); // disconnect after queued windows have been enqueued

        let drain_timeout = if self.transcript_only {
            TRANSCRIPT_STALL_TIMEOUT
        } else {
            DRAIN_TIMEOUT
        };
        let mut deadline = Instant::now() + drain_timeout;
        let mut pending = lock(&self.state).pending.iter().sum::<usize>();
        let mut completed = false;
        loop {
            if cancelled.load(Ordering::Relaxed) {
                mark_pending_incomplete(&self.state, "Live transcription was cancelled.");
                self.cancelled.store(true, Ordering::Relaxed);
                break;
            }
            match self.done.recv_timeout(DRAIN_POLL) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                    completed = true;
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.transcript_only {
                        let remaining = lock(&self.state).pending.iter().sum::<usize>();
                        if remaining < pending {
                            deadline = Instant::now() + drain_timeout;
                        }
                        pending = remaining;
                    }
                    if Instant::now() < deadline {
                        continue;
                    }
                    mark_pending_incomplete(
                        &self.state,
                        "Live transcription did not finish in time.",
                    );
                    self.cancelled.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            mark_all_incomplete(
                &self.state,
                "The live transcription worker stopped unexpectedly.",
            );
            completed = false;
        }
        let mut state = lock(&self.state);
        if completed && state.status != CaptionStatus::Degraded {
            state.status = CaptionStatus::Stopped;
        }
        for (track, builder) in state.tracks.iter_mut().zip(&self.builders) {
            track.checked_audio_coverage = track.complete && !builder.omitted_signal;
        }
        std::mem::take(&mut state.tracks)
    }

    fn submit(&mut self, windows: Vec<Window>, wait_for_capacity: Option<&AtomicBool>) {
        let Some(sender) = self.sender.as_ref() else {
            return;
        };
        for mut window in windows {
            let source = window.source;
            if window.samples.len() > MAX_QUEUED_WINDOW_SAMPLES {
                mark_incomplete(
                    &self.state,
                    source,
                    "A live transcription window exceeded its size limit.",
                    true,
                );
                continue;
            }
            let deadline = Instant::now() + TRANSCRIPT_STALL_TIMEOUT;
            let queued = loop {
                let queued = {
                    let mut state = lock(&self.state);
                    let queued = sender.try_send(window);
                    if queued.is_ok() {
                        state.pending[source.index()] += 1;
                    }
                    queued
                };
                match queued {
                    Err(TrySendError::Full(remaining))
                        if Instant::now() < deadline
                            && wait_for_capacity
                                .is_some_and(|cancelled| !cancelled.load(Ordering::Relaxed)) =>
                    {
                        window = remaining;
                        thread::sleep(DRAIN_POLL);
                    }
                    result => break result,
                }
            };
            match queued {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    mark_incomplete(&self.state, source, "Live transcription fell behind.", true)
                }
                Err(TrySendError::Disconnected(_)) => mark_incomplete(
                    &self.state,
                    source,
                    "The live transcription worker stopped.",
                    true,
                ),
            }
        }
    }
}

impl Drop for LiveCaptions {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct LiveState {
    status: CaptionStatus,
    recent: VecDeque<Caption>,
    tracks: [CaptionTrack; 2],
    track_text_bytes: [usize; 2],
    pending: [usize; 2],
    dropped_windows: u64,
    last_error: Option<String>,
}

impl LiveState {
    fn new(config: &Configuration) -> Self {
        let model = config
            .model
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self {
            status: CaptionStatus::Listening,
            recent: VecDeque::new(),
            tracks: std::array::from_fn(|_| CaptionTrack {
                complete: true,
                backend: String::new(),
                model: model.clone(),
                ..Default::default()
            }),
            track_text_bytes: [0; 2],
            pending: [0; 2],
            dropped_windows: 0,
            last_error: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Window {
    pub(crate) source: CaptionSource,
    pub(crate) start_sample: u64,
    pub(crate) emit_after_sample: u64,
    pub(crate) samples: Vec<i16>,
}

struct ActiveWindow {
    start_sample: u64,
    emit_after_sample: u64,
    samples: Vec<i16>,
    voiced_samples: usize,
    silence_samples: usize,
}

pub(crate) struct WindowBuilder {
    max_samples: usize,
    source: CaptionSource,
    expected_sample: Option<u64>,
    frame_start: u64,
    frame: Vec<i16>,
    pre_roll: VecDeque<(u64, Vec<i16>)>,
    pre_roll_samples: usize,
    active: Option<ActiveWindow>,
    decoded_through: u64,
    omitted_signal: bool,
    quiet: Option<QuietSpeech>,
}

impl WindowBuilder {
    fn captions(source: CaptionSource) -> Self {
        Self {
            quiet: Some(QuietSpeech::default()),
            ..Self::new(source)
        }
    }

    pub(crate) fn new(source: CaptionSource) -> Self {
        Self::with_max_samples(source, MAX_WINDOW_SAMPLES)
    }

    pub(crate) fn with_max_samples(source: CaptionSource, max_samples: usize) -> Self {
        Self {
            max_samples,
            source,
            expected_sample: None,
            frame_start: 0,
            frame: Vec::with_capacity(FRAME_SAMPLES),
            pre_roll: VecDeque::new(),
            pre_roll_samples: 0,
            active: None,
            decoded_through: 0,
            omitted_signal: false,
            quiet: None,
        }
    }

    pub(crate) fn push(&mut self, start_sample: u64, pcm: &[i16]) -> (Vec<Window>, bool) {
        let mut start = start_sample;
        let mut input = pcm;
        let mut windows = Vec::new();
        let mut discontinuity = false;
        if let Some(expected) = self.expected_sample {
            if start > expected {
                windows.extend(self.flush());
            } else if start < expected {
                let overlap = expected.saturating_sub(start) as usize;
                if overlap >= input.len() {
                    return (windows, true);
                }
                input = &input[overlap..];
                start = expected;
                discontinuity = true;
            }
        } else {
            self.frame_start = start;
        }
        self.expected_sample = Some(start.saturating_add(input.len() as u64));
        let mut offset = 0;
        while offset < input.len() {
            if self.frame.is_empty() {
                self.frame_start = start + offset as u64;
            }
            let count = (FRAME_SAMPLES - self.frame.len()).min(input.len() - offset);
            self.frame.extend_from_slice(&input[offset..offset + count]);
            offset += count;
            if self.frame.len() == FRAME_SAMPLES {
                let frame = std::mem::replace(&mut self.frame, Vec::with_capacity(FRAME_SAMPLES));
                let frame_start = self.frame_start;
                windows.extend(self.process_frame(frame_start, frame));
            }
        }
        (windows, discontinuity)
    }

    fn process_frame(&mut self, start_sample: u64, mut frame: Vec<i16>) -> Vec<Window> {
        let voiced = match &mut self.quiet {
            Some(detector) => detector.process(&mut frame),
            None => rms(&frame) >= VOICE_RMS,
        };
        if self.active.is_none() && voiced {
            let mut start = start_sample;
            let mut samples = Vec::with_capacity(PRE_ROLL_SAMPLES + FRAME_SAMPLES);
            for (at, prior) in &self.pre_roll {
                if samples.is_empty() {
                    start = *at;
                }
                samples.extend_from_slice(prior);
            }
            if samples.is_empty() {
                start = start_sample;
            }
            samples.extend_from_slice(&frame);
            self.active = Some(ActiveWindow {
                start_sample: start,
                emit_after_sample: start,
                samples,
                voiced_samples: frame.len(),
                silence_samples: 0,
            });
        } else if let Some(active) = &mut self.active {
            active.samples.extend_from_slice(&frame);
            if voiced {
                active.voiced_samples = active.voiced_samples.saturating_add(frame.len());
                active.silence_samples = 0;
            } else {
                active.silence_samples = active.silence_samples.saturating_add(frame.len());
            }
        }

        self.push_preroll(start_sample, frame.clone());

        let mut windows = Vec::new();
        if let Some(active) = &self.active {
            if active.silence_samples >= SILENCE_CLOSE_SAMPLES {
                if let Some(window) = self.close_active(true) {
                    windows.push(window);
                }
            } else if active.samples.len() >= self.max_samples
                && let Some(window) = self.split_active()
            {
                windows.push(window);
            }
        }
        windows
    }

    fn push_preroll(&mut self, start_sample: u64, frame: Vec<i16>) {
        self.pre_roll_samples += frame.len();
        self.pre_roll.push_back((start_sample, frame));
        while self.pre_roll_samples > PRE_ROLL_SAMPLES {
            let Some((at, removed)) = self.pre_roll.pop_front() else {
                break;
            };
            if self
                .active
                .as_ref()
                .is_none_or(|active| active.start_sample > at)
            {
                self.check_omitted(at, &removed);
            }
            self.pre_roll_samples = self.pre_roll_samples.saturating_sub(removed.len());
        }
    }

    fn check_omitted(&mut self, start: u64, samples: &[i16]) {
        let covered = self
            .decoded_through
            .saturating_sub(start)
            .min(samples.len() as u64) as usize;
        let signal_floor = f64::from(crate::capture_health::SIGNAL_FLOOR) * 32768.0;
        self.omitted_signal |= samples[covered..]
            .chunks(FRAME_SAMPLES)
            .any(|frame| rms(frame) >= signal_floor);
    }

    fn close_active(&mut self, keep_tail: bool) -> Option<Window> {
        let mut active = self.active.take()?;
        let still_buffered_from =
            self.pre_roll
                .front()
                .map_or(active.samples.len(), |(start, _)| {
                    start
                        .saturating_sub(active.start_sample)
                        .min(active.samples.len() as u64) as usize
                });
        if active.voiced_samples < MIN_VOICED_SAMPLES {
            self.check_omitted(active.start_sample, &active.samples[..still_buffered_from]);
            return None;
        }
        if keep_tail && active.silence_samples > TAIL_SAMPLES {
            let trim = active.silence_samples - TAIL_SAMPLES;
            let kept = active.samples.len().saturating_sub(trim);
            if kept < still_buffered_from {
                self.check_omitted(
                    active.start_sample.saturating_add(kept as u64),
                    &active.samples[kept..still_buffered_from],
                );
            }
            active.samples.truncate(kept);
        }
        self.decoded_through = self.decoded_through.max(
            active
                .start_sample
                .saturating_add(active.samples.len() as u64),
        );
        Some(Window {
            source: self.source,
            start_sample: active.start_sample,
            emit_after_sample: active.emit_after_sample,
            samples: active.samples,
        })
    }

    fn split_active(&mut self) -> Option<Window> {
        let active = self.active.take()?;
        let boundary = active
            .start_sample
            .saturating_add(active.samples.len() as u64);
        self.decoded_through = self.decoded_through.max(boundary);
        let window = Window {
            source: self.source,
            start_sample: active.start_sample,
            emit_after_sample: active.emit_after_sample,
            samples: active.samples.clone(),
        };
        let overlap = CONTEXT_OVERLAP_SAMPLES.min(active.samples.len());
        let offset = active.samples.len().saturating_sub(overlap);
        self.active = Some(ActiveWindow {
            start_sample: active.start_sample.saturating_add(offset as u64),
            emit_after_sample: boundary,
            samples: active.samples[offset..].to_vec(),
            voiced_samples: 0,
            silence_samples: 0,
        });
        Some(window)
    }

    fn flush(&mut self) -> Vec<Window> {
        let mut windows = Vec::new();
        if !self.frame.is_empty() {
            let frame = std::mem::take(&mut self.frame);
            windows.extend(self.process_frame(self.frame_start, frame));
        }
        if let Some(window) = self.close_active(false) {
            windows.push(window);
        }
        while let Some((start, frame)) = self.pre_roll.pop_front() {
            self.check_omitted(start, &frame);
        }
        self.pre_roll_samples = 0;
        self.frame = Vec::with_capacity(FRAME_SAMPLES);
        self.expected_sample = None;
        if let Some(detector) = &mut self.quiet {
            *detector = QuietSpeech::default();
        }
        windows
    }
}

fn aggregate_label(current: &str, incoming: &str) -> String {
    if current.is_empty() {
        return incoming.to_owned();
    }
    if current == incoming || current == "mixed" {
        return current.to_owned();
    }
    "mixed".to_owned()
}

fn transcription_worker(
    config: Configuration,
    receiver: Receiver<Window>,
    state: Arc<Mutex<LiveState>>,
    cancelled: Arc<AtomicBool>,
    transcript_only: bool,
) {
    let mut transcriber = Transcriber::new(&config);
    let use_pipe = transcript_only || matches!(config.runtime, Runtime::Cohere { .. });
    while !cancelled.load(Ordering::Relaxed) {
        let window = match receiver.recv() {
            Ok(window) => window,
            Err(_) => break,
        };
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        match transcribe_window(&mut transcriber, &window, &cancelled, use_pipe) {
            Ok(transcript) => append_transcript(&state, &window, transcript),
            Err(error)
                if error.kind() == io::ErrorKind::Interrupted
                    && cancelled.load(Ordering::Relaxed) =>
            {
                break;
            }
            Err(error) => mark_incomplete(
                &state,
                window.source,
                &format!("Live transcription failed: {}", error),
                error.kind() == io::ErrorKind::TimedOut,
            ),
        }
        lock(&state).pending[window.source.index()] -= 1;
    }
    lock(&state).pending = [0; 2];
}

/// Run the bounded bundled pilot through the same window and caption handling
/// as capture. Timing remains part of the separate speech calibration.
pub fn live_pilot_cue_coverage(
    config: &Configuration,
    sample: &sonafolio_speech::calibration::Sample,
    backend: &str,
    cancelled: &AtomicBool,
) -> io::Result<Option<bool>> {
    if !sample.checks_pilot_reference(config) {
        return Ok(None);
    }

    let mut config = config.clone();
    config.fallbacks.clear();
    config.prompt = None;
    config.timeout = config.timeout.min(MAX_WINDOW_TIMEOUT);
    let use_pipe = matches!(config.runtime, Runtime::Cohere { .. });
    let mut builder = WindowBuilder::captions(CaptionSource::Microphone);
    let pcm = hound::WavReader::new(Cursor::new(sample.full_wav_bytes()))
        .and_then(|wav| wav.into_samples::<i16>().collect::<Result<Vec<_>, _>>())
        .map_err(io::Error::other)?;
    let (mut windows, _) = builder.push(0, &pcm);
    windows.extend(builder.flush());
    let state = Arc::new(Mutex::new(LiveState::new(&config)));
    let mut transcriber = Transcriber::new(&config);
    for window in windows {
        let output = transcribe_window(&mut transcriber, &window, cancelled, use_pipe)?;
        if output.backend != backend {
            return Ok(None);
        }
        append_transcript(&state, &window, output);
    }
    let mut state = lock(&state);
    let captions = std::mem::take(&mut state.tracks[0].captions);
    let segments: Vec<_> = captions
        .into_iter()
        .map(|caption| sonafolio_speech::Segment {
            start_ms: caption.start_ms,
            end_ms: caption.end_ms,
            text: caption.text,
        })
        .collect();
    Ok(Some(sonafolio_speech::calibration::preserves_pilot_cues(
        &segments,
    )))
}

pub(super) fn transcribe_window(
    transcriber: &mut Transcriber<'_>,
    window: &Window,
    cancelled: &AtomicBool,
    use_pipe: bool,
) -> io::Result<Transcript> {
    if window.samples.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "empty live audio window",
        ));
    }
    let spec = WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE as u32,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    if use_pipe {
        let mut buffer = Cursor::new(Vec::with_capacity(44 + window.samples.len() * 2));
        write_window_wav(
            WavWriter::new(&mut buffer, spec).map_err(io::Error::other)?,
            &window.samples,
        )?;
        return transcriber.transcribe_wav_bytes(buffer.into_inner(), cancelled);
    }
    let dir = tempfile::tempdir()?;
    let wav_path = dir.path().join("window.wav");
    write_window_wav(
        WavWriter::create(&wav_path, spec).map_err(io::Error::other)?,
        &window.samples,
    )?;
    transcriber.transcribe_file(&wav_path, cancelled)
}

fn write_window_wav(mut wav: WavWriter<impl Write + Seek>, samples: &[i16]) -> io::Result<()> {
    for sample in samples {
        wav.write_sample(*sample).map_err(io::Error::other)?;
    }
    wav.finalize().map_err(io::Error::other)
}

fn append_transcript(state: &Arc<Mutex<LiveState>>, window: &Window, transcript: Transcript) {
    let source_index = window.source.index();
    let window_end = window
        .start_sample
        .saturating_add(window.samples.len() as u64);
    let duration_ms = window.samples.len() as u64 * 1_000 / SAMPLE_RATE;
    let mut captions = Vec::new();
    for segment in transcript.segments {
        if segment.end_ms < segment.start_ms
            || segment.end_ms > duration_ms.saturating_add(100)
            || segment.text.trim().is_empty()
            || segment.text.len() > MAX_CAPTION_TEXT_BYTES
        {
            mark_incomplete(
                state,
                window.source,
                "The speech helper returned an invalid live caption.",
                false,
            );
            continue;
        }
        let start_sample = window
            .start_sample
            .saturating_add(segment.start_ms.saturating_mul(SAMPLE_RATE) / 1_000);
        let end_sample = window
            .start_sample
            .saturating_add(segment.end_ms.saturating_mul(SAMPLE_RATE) / 1_000)
            .min(window_end);
        if end_sample < start_sample {
            continue;
        }
        let owned_start_sample = start_sample.max(window.emit_after_sample);
        if end_sample <= owned_start_sample {
            continue;
        }
        let mut text = segment.text.trim().to_owned();
        if start_sample < window.emit_after_sample {
            let previous = lock(state).tracks[source_index]
                .captions
                .last()
                .map(|caption| caption.text.clone());
            if let Some(previous) = previous {
                text = strip_duplicate_prefix(&previous, &text, 3);
                if text.is_empty() {
                    continue;
                }
            }
        }
        captions.push(Caption {
            source: window.source,
            start_ms: owned_start_sample.saturating_mul(1_000) / SAMPLE_RATE,
            end_ms: end_sample.saturating_mul(1_000) / SAMPLE_RATE,
            text,
            language: transcript.language.clone(),
        });
    }

    let mut state = lock(state);
    {
        let track = &mut state.tracks[source_index];
        track.backend = aggregate_label(&track.backend, &transcript.backend);
        track.weights_file = Some(transcript.weights_file);
        track.model = transcript.model;
        if let Some(language) = transcript.language {
            track.language = Some(match track.language.as_deref() {
                Some(existing) => aggregate_label(existing, &language),
                None => language,
            });
        }
    }
    for caption in captions {
        let next_size = state.track_text_bytes[source_index].saturating_add(caption.text.len());
        if state.tracks[source_index].captions.len() >= MAX_TRACK_CAPTIONS
            || next_size > MAX_TRACK_TEXT_BYTES
        {
            state.tracks[source_index].complete = false;
            state.status = CaptionStatus::Degraded;
            state.last_error = Some("The live caption history reached its size limit.".into());
            break;
        }
        state.track_text_bytes[source_index] = next_size;
        state.tracks[source_index].captions.push(caption.clone());
        state.recent.push_back(caption);
        while state.recent.len() > SNAPSHOT_CAPTIONS {
            state.recent.pop_front();
        }
    }
}

fn mark_incomplete(
    state: &Arc<Mutex<LiveState>>,
    source: CaptionSource,
    message: &str,
    dropped: bool,
) {
    let mut state = lock(state);
    state.tracks[source.index()].complete = false;
    state.status = CaptionStatus::Degraded;
    state.last_error = Some(message.chars().take(400).collect());
    if dropped {
        state.dropped_windows = state.dropped_windows.saturating_add(1);
    }
}

fn mark_all_incomplete(state: &Arc<Mutex<LiveState>>, message: &str) {
    let mut state = lock(state);
    for track in &mut state.tracks {
        track.complete = false;
    }
    state.status = CaptionStatus::Degraded;
    state.last_error = Some(message.chars().take(400).collect());
}

fn mark_pending_incomplete(state: &Arc<Mutex<LiveState>>, message: &str) {
    let mut state = lock(state);
    if state.pending == [0; 2] {
        return;
    }
    for (index, pending) in state.pending.into_iter().enumerate() {
        if pending > 0 {
            state.tracks[index].complete = false;
        }
    }
    state.status = CaptionStatus::Degraded;
    state.last_error = Some(message.into());
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a provisioned speech runtime, weights and the bundled pilot as PCM WAV"]
    fn bundled_pilot_through_live_windows() {
        let variable = |name| std::env::var_os(name).unwrap_or_else(|| panic!("Set {name}"));
        let cancelled = AtomicBool::new(false);
        let backend = std::env::var("SONAFOLIO_TEST_EXPECT_BACKEND").expect("Set expected backend");
        let sample = sonafolio_speech::calibration::Sample::from_wav(
            std::path::Path::new(&variable("SONAFOLIO_TEST_WAV")),
            &cancelled,
        )
        .unwrap()
        .with_pilot_reference();
        let runtime = if backend == "coreml" {
            Runtime::WhisperCppCoreMl
        } else {
            Runtime::WhisperCpp {
                cpu_only: backend == "cpu",
            }
        };
        let config = Configuration {
            executable: variable("SONAFOLIO_TEST_WHISPER").into(),
            model: variable("SONAFOLIO_TEST_MODEL").into(),
            language: None,
            prompt: None,
            runtime,
            fallbacks: Vec::new(),
            timeout: MAX_WINDOW_TIMEOUT,
        };
        let coverage = live_pilot_cue_coverage(&config, &sample, &backend, &cancelled)
            .unwrap()
            .expect("Production windows must run on the expected backend");
        println!("backend={backend} production_live_bilingual_coverage={coverage}");
    }

    #[cfg(unix)]
    #[test]
    fn a_timed_out_inference_window_counts_as_dropped() {
        use std::{fs, os::unix::fs::PermissionsExt};

        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("whisper-cli");
        fs::write(&executable, "#!/bin/sh\nexec sleep 5\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let config = Configuration {
            executable,
            model: dir.path().join("test-model.bin"),
            language: None,
            prompt: None,
            runtime: Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: Duration::from_millis(100),
        };
        let (mut live, feed) = LiveCaptions::start(config).unwrap();
        live.submit(
            vec![Window {
                source: CaptionSource::Microphone,
                start_sample: 0,
                emit_after_sample: 0,
                samples: vec![1000; FRAME_SAMPLES],
            }],
            None,
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while feed.pending_windows() > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let snapshot = feed.snapshot();
        assert_eq!(snapshot.status, CaptionStatus::Degraded);
        assert_eq!(snapshot.dropped_windows, 1);
        assert_eq!(snapshot.pending_windows, 0);
    }

    #[test]
    fn quiet_replies_reach_captions_without_changing_voice_matching_or_timing() {
        let mut input = vec![0; FRAME_SAMPLES * 6];
        for _ in 0..3 {
            input.extend((0..FRAME_SAMPLES).map(|i| {
                let amp = if i < 800 { 95 } else { 40 };
                if i % 80 < 40 { amp } else { -amp }
            }));
        }
        input.extend([0; FRAME_SAMPLES * 7]);
        let original = input.clone();
        let mut voice = WindowBuilder::new(CaptionSource::Meeting);
        assert!(voice.push(0, &input).0.is_empty());
        for source in [CaptionSource::Microphone, CaptionSource::Meeting] {
            let mut captions = WindowBuilder::captions(source);
            let mut normal = WindowBuilder::captions(source);
            let loud = input.iter().map(|s| s * 10).collect::<Vec<_>>();
            let expected = normal.push(0, &loud).0;
            let mut windows = Vec::new();
            for (i, chunk) in input.chunks(513).enumerate() {
                windows.extend(captions.push((i * 513) as u64, chunk).0);
            }
            assert_eq!(windows.len(), 1);
            assert_eq!(windows[0].start_sample, expected[0].start_sample);
            assert_eq!(windows[0].samples.len(), expected[0].samples.len());
            assert!(windows[0].samples.iter().any(|s| s.unsigned_abs() > 250));
            assert_eq!(input, original);
            assert!(!captions.omitted_signal);
        }
    }

    #[test]
    fn voiced_windows_do_not_mask_quiet_signal_outside_them() {
        for source in [CaptionSource::Microphone, CaptionSource::Meeting] {
            let mut builder = WindowBuilder::new(source);
            let mut signal = vec![100; 4 * FRAME_SAMPLES];
            signal.extend([0; 8 * FRAME_SAMPLES]);
            signal.extend([2400; 5 * FRAME_SAMPLES]);
            signal.extend([0; 7 * FRAME_SAMPLES]);
            let (mut windows, _) = builder.push(0, &signal);
            windows.extend(builder.flush());
            assert!(windows.iter().any(|window| window.source == source));
            assert!(builder.omitted_signal);
        }
    }

    #[test]
    fn short_signal_discard_is_distinguished_from_silence() {
        let mut builder = WindowBuilder::new(CaptionSource::Microphone);
        builder.push(0, &[1; FRAME_SAMPLES]);
        assert!(builder.flush().is_empty());
        assert!(!builder.omitted_signal);
        builder.push(FRAME_SAMPLES as u64, &[2000; FRAME_SAMPLES]);
        assert!(builder.flush().is_empty());
        assert!(builder.omitted_signal);
    }

    #[test]
    fn caption_pages_keep_late_rows_from_each_source() {
        let row = |source, start_ms| Caption {
            source,
            start_ms,
            end_ms: start_ms + 10,
            text: format!("{start_ms}"),
            language: None,
        };
        let state = Arc::new(Mutex::new(LiveState {
            status: CaptionStatus::Listening,
            recent: VecDeque::new(),
            tracks: [
                CaptionTrack {
                    captions: vec![row(CaptionSource::Microphone, 300)],
                    ..Default::default()
                },
                CaptionTrack::default(),
            ],
            track_text_bytes: [0; 2],
            pending: [0; 2],
            dropped_windows: 0,
            last_error: None,
        }));
        let feed = LiveFeed {
            state: state.clone(),
        };
        let (first, cursor) = feed.page([0; 2]);
        assert_eq!(first[0].start_ms, 300);
        lock(&state).tracks[1]
            .captions
            .push(row(CaptionSource::Meeting, 100));
        let (late, cursor) = feed.page(cursor);
        assert_eq!(late[0].start_ms, 100);
        assert_eq!(cursor, [1, 1]);
    }

    #[test]
    fn silence_does_not_create_transcription_windows() {
        let mut builder = WindowBuilder::new(CaptionSource::Microphone);
        let silence = vec![0_i16; SAMPLE_RATE as usize * 3];
        let (windows, discontinuity) = builder.push(80_000, &silence);
        assert!(windows.is_empty());
        assert!(!discontinuity);
        assert!(builder.flush().is_empty());
    }

    #[test]
    fn silence_boundary_emits_one_bounded_utterance_with_absolute_times() {
        let mut builder = WindowBuilder::new(CaptionSource::Meeting);
        let mut pcm = vec![0_i16; FRAME_SAMPLES * 3];
        pcm.extend(vec![1_000_i16; FRAME_SAMPLES * 10]);
        pcm.extend(vec![0_i16; FRAME_SAMPLES * 10]);
        let (mut windows, discontinuity) = builder.push(160_000, &pcm);
        windows.extend(builder.flush());
        assert!(!discontinuity);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].source, CaptionSource::Meeting);
        assert_eq!(windows[0].start_sample, 160_000 + FRAME_SAMPLES as u64);
        assert!(windows[0].samples.len() <= MAX_WINDOW_SAMPLES);
        assert!(windows[0].samples.len() >= MIN_VOICED_SAMPLES);
    }

    #[test]
    fn continuous_speech_is_split_with_context_and_unique_emission_boundary() {
        let mut builder = WindowBuilder::new(CaptionSource::Microphone);
        let speech = vec![1_000_i16; MAX_WINDOW_SAMPLES + FRAME_SAMPLES * 3];
        let (mut windows, _) = builder.push(0, &speech);
        windows.extend(builder.flush());
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].samples.len(), MAX_WINDOW_SAMPLES);
        assert!(windows[1].samples.len() <= CONTEXT_OVERLAP_SAMPLES + FRAME_SAMPLES * 3);
        assert_eq!(windows[1].emit_after_sample, MAX_WINDOW_SAMPLES as u64);
        assert!(windows[1].start_sample < windows[1].emit_after_sample);
    }

    #[test]
    fn forward_source_clock_gap_flushes_and_resets_without_degrading() {
        let mut builder = WindowBuilder::new(CaptionSource::Meeting);
        let speech = vec![1_000_i16; FRAME_SAMPLES * 5];
        assert!(!builder.push(1_000, &speech).1);
        let (windows, discontinuity) = builder.push(11_000, &speech);
        assert!(!discontinuity);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].start_sample, 1_000);
        let tail = builder.flush();
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].start_sample, 11_000);
    }

    #[test]
    fn backward_source_clock_overlap_marks_track_incomplete() {
        let mut builder = WindowBuilder::new(CaptionSource::Microphone);
        let speech = vec![1_000_i16; FRAME_SAMPLES * 5];
        assert!(!builder.push(1_000, &speech).1);
        let (windows, discontinuity) = builder.push(7_000, &speech);
        assert!(discontinuity);
        assert!(windows.is_empty());
        assert_eq!(builder.expected_sample, Some(15_000));
    }

    #[test]
    fn a_full_job_queue_drops_without_blocking_and_marks_only_the_dropped_track() {
        let state = Arc::new(Mutex::new(LiveState {
            status: CaptionStatus::Listening,
            recent: VecDeque::new(),
            tracks: [
                CaptionTrack {
                    complete: true,
                    ..Default::default()
                },
                CaptionTrack {
                    complete: true,
                    ..Default::default()
                },
            ],
            track_text_bytes: [0; 2],
            pending: [0; 2],
            dropped_windows: 0,
            last_error: None,
        }));
        let (sender, _receiver) = mpsc::sync_channel(0);
        let (done_tx, done) = mpsc::channel();
        drop(done_tx);
        let mut live = LiveCaptions {
            sender: Some(sender),
            builders: [
                WindowBuilder::new(CaptionSource::Microphone),
                WindowBuilder::new(CaptionSource::Meeting),
            ],
            worker: None,
            done,
            cancelled: Arc::new(AtomicBool::new(false)),
            state: Arc::clone(&state),
            transcript_only: false,
        };
        live.submit(
            vec![Window {
                source: CaptionSource::Microphone,
                start_sample: 0,
                emit_after_sample: 0,
                samples: vec![1; FRAME_SAMPLES],
            }],
            None,
        );
        let state = lock(&state);
        assert_eq!(state.dropped_windows, 1);
        assert!(!state.tracks[0].complete);
        assert!(state.tracks[1].complete);
    }

    #[test]
    fn transcript_only_queue_keeps_bounded_windows_until_the_worker_can_take_them() {
        let state = Arc::new(Mutex::new(LiveState {
            status: CaptionStatus::Listening,
            recent: VecDeque::new(),
            tracks: [CaptionTrack::default(), CaptionTrack::default()],
            track_text_bytes: [0; 2],
            pending: [0; 2],
            dropped_windows: 0,
            last_error: None,
        }));
        let (sender, receiver) = mpsc::sync_channel(TRANSCRIPT_QUEUE_CAPACITY);
        let (done_sender, done) = mpsc::channel();
        drop(done_sender);
        let mut live = LiveCaptions {
            sender: Some(sender),
            builders: [
                WindowBuilder::new(CaptionSource::Microphone),
                WindowBuilder::new(CaptionSource::Meeting),
            ],
            worker: None,
            done,
            cancelled: Arc::new(AtomicBool::new(false)),
            state: Arc::clone(&state),
            transcript_only: true,
        };
        assert!(
            TRANSCRIPT_QUEUE_CAPACITY * MAX_QUEUED_WINDOW_SAMPLES * std::mem::size_of::<i16>()
                <= MAX_TRANSCRIPT_QUEUE_BYTES
        );

        live.submit(
            (0..=TRANSCRIPT_QUEUE_CAPACITY)
                .map(|index| Window {
                    source: CaptionSource::Meeting,
                    start_sample: index as u64,
                    emit_after_sample: index as u64,
                    samples: vec![1000; FRAME_SAMPLES],
                })
                .collect(),
            None,
        );

        let snapshot = LiveFeed { state }.snapshot();
        assert_eq!(snapshot.pending_windows, TRANSCRIPT_QUEUE_CAPACITY);
        assert_eq!(snapshot.dropped_windows, 1);
        assert_eq!(snapshot.status, CaptionStatus::Degraded);
        assert_eq!(receiver.try_iter().count(), TRANSCRIPT_QUEUE_CAPACITY);
    }

    #[test]
    fn oversized_transcript_only_windows_are_rejected_before_queueing() {
        let state = Arc::new(Mutex::new(LiveState::new(&Configuration {
            executable: "whisper-cli".into(),
            model: "model.bin".into(),
            language: None,
            prompt: None,
            runtime: Runtime::WhisperCpp { cpu_only: true },
            fallbacks: Vec::new(),
            timeout: MAX_WINDOW_TIMEOUT,
        })));
        let (sender, receiver) = mpsc::sync_channel(1);
        let (done_sender, done) = mpsc::channel();
        drop(done_sender);
        let mut live = LiveCaptions {
            sender: Some(sender),
            builders: [
                WindowBuilder::new(CaptionSource::Microphone),
                WindowBuilder::new(CaptionSource::Meeting),
            ],
            worker: None,
            done,
            cancelled: Arc::new(AtomicBool::new(false)),
            state: Arc::clone(&state),
            transcript_only: true,
        };
        live.submit(
            vec![Window {
                source: CaptionSource::Microphone,
                start_sample: 0,
                emit_after_sample: 0,
                samples: vec![1000; MAX_QUEUED_WINDOW_SAMPLES + 1],
            }],
            None,
        );
        let snapshot = LiveFeed { state }.snapshot();
        assert_eq!(snapshot.pending_windows, 0);
        assert_eq!(snapshot.dropped_windows, 1);
        assert_eq!(snapshot.status, CaptionStatus::Degraded);
        assert_eq!(receiver.try_iter().count(), 0);
    }

    #[test]
    fn transcript_segments_keep_source_identity_and_add_absolute_offsets() {
        let state = Arc::new(Mutex::new(LiveState {
            status: CaptionStatus::Listening,
            recent: VecDeque::new(),
            tracks: [
                CaptionTrack {
                    complete: true,
                    ..Default::default()
                },
                CaptionTrack {
                    complete: true,
                    ..Default::default()
                },
            ],
            track_text_bytes: [0; 2],
            pending: [0; 2],
            dropped_windows: 0,
            last_error: None,
        }));
        let transcript = Transcript {
            segments: vec![sonafolio_speech::Segment {
                text: "hello".into(),
                start_ms: 100,
                end_ms: 500,
            }],
            language: Some("en".into()),
            backend: "cpu".into(),
            initialized_ggml_backend: None,
            weights_file: "model.bin".into(),
            model: "tiny".into(),
        };
        append_transcript(
            &state,
            &Window {
                source: CaptionSource::Meeting,
                start_sample: 160_000,
                emit_after_sample: 160_000,
                samples: vec![0; SAMPLE_RATE as usize],
            },
            transcript,
        );
        {
            let mut session = lock(&state);
            let caption = session.tracks[1].captions[0].clone();
            assert_eq!(caption.source, CaptionSource::Meeting);
            assert_eq!((caption.start_ms, caption.end_ms), (10_100, 10_500));
            assert_eq!(caption.language.as_deref(), Some("en"));
            assert!(session.tracks[0].captions.is_empty());
            session.recent.push_back(Caption {
                source: CaptionSource::Microphone,
                start_ms: 100,
                end_ms: 400,
                text: "An earlier caption returned later".into(),
                language: None,
            });
        }
        let feed = LiveFeed { state };
        let (status, latest) = feed.latest();
        assert_eq!(status, CaptionStatus::Listening);
        assert_eq!(latest.as_ref(), feed.snapshot().captions.last());
        assert_eq!(latest.unwrap().source, CaptionSource::Meeting);
    }

    #[test]
    fn straddling_context_segment_is_kept_and_clamped_to_its_owned_time() {
        let state = Arc::new(Mutex::new(LiveState {
            status: CaptionStatus::Listening,
            recent: VecDeque::new(),
            tracks: [
                CaptionTrack {
                    complete: true,
                    ..Default::default()
                },
                CaptionTrack {
                    complete: true,
                    ..Default::default()
                },
            ],
            track_text_bytes: [0; 2],
            pending: [0; 2],
            dropped_windows: 0,
            last_error: None,
        }));
        lock(&state).tracks[1].captions.push(Caption {
            source: CaptionSource::Meeting,
            start_ms: 7_600,
            end_ms: 8_000,
            text: "we chose the".into(),
            language: Some("en".into()),
        });
        append_transcript(
            &state,
            &Window {
                source: CaptionSource::Meeting,
                start_sample: 120_000,
                emit_after_sample: 128_000,
                samples: vec![0; SAMPLE_RATE as usize * 10],
            },
            Transcript {
                segments: vec![
                    sonafolio_speech::Segment {
                        text: "we chose the".into(),
                        start_ms: 100,
                        end_ms: 500,
                    },
                    sonafolio_speech::Segment {
                        text: "the plan is ready".into(),
                        start_ms: 300,
                        end_ms: 1_000,
                    },
                    sonafolio_speech::Segment {
                        text: "the plan is ready".into(),
                        start_ms: 1_100,
                        end_ms: 1_600,
                    },
                ],
                language: Some("en".into()),
                backend: "cpu".into(),
                initialized_ggml_backend: None,
                weights_file: "model.bin".into(),
                model: "tiny".into(),
            },
        );
        let state = lock(&state);
        assert_eq!(state.tracks[1].captions.len(), 3);
        assert_eq!(state.tracks[1].captions[1].start_ms, 8_000);
        assert_eq!(state.tracks[1].captions[1].end_ms, 8_500);
        assert_eq!(state.tracks[1].captions[1].text, "the plan is ready");
        assert_eq!(state.tracks[1].captions[2].start_ms, 8_600);
        assert_eq!(state.tracks[1].captions[2].text, "the plan is ready");
    }

    #[test]
    fn only_clear_multiword_prefixes_are_deduplicated_and_labels_accumulate() {
        assert_eq!(
            strip_duplicate_prefix("we chose the plan", "the plan is ready", 3),
            "is ready"
        );
        assert_eq!(
            strip_duplicate_prefix("we chose the", "the plan is ready", 3),
            "the plan is ready"
        );
        assert_eq!(aggregate_label("cpu", "cpu"), "cpu");
        assert_eq!(aggregate_label("cpu", "metal"), "mixed");
        assert_eq!(aggregate_label("mixed", "vulkan"), "mixed");
    }
}
