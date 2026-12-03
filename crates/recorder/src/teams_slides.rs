use super::Control;
use image::{ExtendedColorType, RgbImage, codecs::jpeg::JpegEncoder, imageops::FilterType};
use localscribe_capture::{CaptureWindow, SlideFrame, SlideRegion, TeamsSlideSource};
use std::{
    io,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

const SAMPLE_INTERVAL: Duration = Duration::from_millis(450);
const MAX_FRAME_AGE: Duration = Duration::from_millis(2500);
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(8);
const PIN_TIMEOUT: Duration = Duration::from_secs(8);
#[cfg(windows)]
const FRESH_PIN_REOPEN_DELAY: Duration = Duration::from_secs(1);
#[cfg(windows)]
const FRESH_AUTO_REOPEN_DELAY: Duration = Duration::from_secs(3);
pub(super) const MAX_SLIDE_BYTES: usize = 4 * 1024 * 1024;
static NATIVE_SOURCE: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TeamsSlidesPhase {
    #[default]
    Opening,
    SelectingRegion,
    Capturing,
    Closed,
    Failed,
}

pub struct TeamsSlidePreview {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    source_size: (u32, u32),
}

#[derive(Clone, Default)]
pub struct TeamsSlidesSnapshot {
    pub phase: TeamsSlidesPhase,
    pub preview: Option<Arc<TeamsSlidePreview>>,
    pub saved: usize,
    pub pin_pending: bool,
    pub pin_timed_out: bool,
    pub waiting_for_frame: bool,
    pub error: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
struct ApprovedCrop {
    region: SlideRegion,
    size: (u32, u32),
}

#[derive(Default)]
struct State {
    snapshot: TeamsSlidesSnapshot,
    crop: Option<ApprovedCrop>,
    pin_requested_at: Option<Instant>,
}

#[derive(Default)]
pub(super) struct SlideSession {
    cancelled: AtomicBool,
    state: Mutex<State>,
    changed: Condvar,
}

impl SlideSession {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(super) fn close(&self) {
        self.finish(None);
    }

    pub(super) fn publish(&self, action: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let state = self.lock();
        if self.is_cancelled() || state.snapshot.phase != TeamsSlidesPhase::Capturing {
            return Err(stopped());
        }
        action()
    }

    fn finish(&self, error: Option<String>) {
        let mut state = self.lock();
        self.cancelled.store(true, Ordering::Release);
        state.snapshot.preview = None;
        state.snapshot.pin_pending = false;
        state.pin_requested_at = None;
        state.snapshot.waiting_for_frame = false;
        if state.snapshot.phase != TeamsSlidesPhase::Failed {
            state.snapshot.phase = if error.is_some() {
                TeamsSlidesPhase::Failed
            } else {
                TeamsSlidesPhase::Closed
            };
            state.snapshot.error = error;
        }
        self.changed.notify_all();
    }

    fn wait(&self, duration: Duration) {
        let state = self.lock();
        if !self.is_cancelled() {
            drop(self.changed.wait_timeout(state, duration));
        }
    }
}

/// A live, explicitly selected presentation window. Dropping the handle clears the in-memory
/// preview, stops the native source, and prevents outstanding frames from being saved.
pub struct TeamsSlides(Arc<SlideSession>);

impl TeamsSlides {
    pub fn snapshot(&self) -> TeamsSlidesSnapshot {
        self.0.lock().snapshot.clone()
    }

    pub fn confirm(&self, region: SlideRegion) -> io::Result<()> {
        let mut state = self.0.lock();
        let preview = state
            .snapshot
            .preview
            .as_ref()
            .filter(|_| state.snapshot.phase == TeamsSlidesPhase::SelectingRegion)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::WouldBlock, "Wait for a window preview.")
            })?;
        let size = preview.source_size;
        region.pixels(size.0, size.1)?;
        state.crop = Some(ApprovedCrop { region, size });
        state.snapshot.preview = None;
        state.snapshot.phase = TeamsSlidesPhase::Capturing;
        state.snapshot.waiting_for_frame = true;
        self.0.changed.notify_all();
        Ok(())
    }

    pub fn pin(&self) -> io::Result<()> {
        let mut state = self.0.lock();
        if state.snapshot.phase != TeamsSlidesPhase::Capturing {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Select an area in the window preview first.",
            ));
        }
        state.snapshot.pin_pending = true;
        state.snapshot.pin_timed_out = false;
        state.pin_requested_at.get_or_insert_with(Instant::now);
        self.0.changed.notify_all();
        Ok(())
    }
}

impl Drop for TeamsSlides {
    fn drop(&mut self) {
        self.0.close();
    }
}

pub(super) struct StartSlides {
    shared: Arc<SlideSession>,
    target: CaptureWindow,
    control: Sender<Control>,
}

impl StartSlides {
    pub(super) fn prepare(target: CaptureWindow, control: Sender<Control>) -> (TeamsSlides, Self) {
        let shared = Arc::new(SlideSession::default());
        let handle = TeamsSlides(Arc::clone(&shared));
        (
            handle,
            Self {
                shared,
                target,
                control,
            },
        )
    }

    pub(super) fn close(self) {
        self.shared.close();
    }

    pub(super) fn launch(self) -> Arc<SlideSession> {
        let shared = Arc::clone(&self.shared);
        let started = thread::Builder::new()
            .name("localscribe-teams-slides".into())
            .spawn(move || {
                let result = self.run();
                let error = if self.shared.is_cancelled() {
                    None
                } else {
                    result.err().map(|error| error.to_string())
                };
                self.shared.finish(error);
            });
        if let Err(error) = started {
            shared.finish(Some(error.to_string()));
        }
        shared
    }

    fn run(&self) -> io::Result<()> {
        // Waiting for the previous native source never blocks the audio worker. This lock
        // also serializes rapid chooser changes, including when a waiting chooser is closed.
        let _access = loop {
            if self.shared.is_cancelled() {
                return Ok(());
            }
            match NATIVE_SOURCE.try_lock() {
                Ok(guard) => break guard,
                Err(TryLockError::Poisoned(error)) => break error.into_inner(),
                Err(TryLockError::WouldBlock) => self.shared.wait(Duration::from_millis(25)),
            }
        };
        let cancelled = &self.shared.cancelled;
        if self.shared.is_cancelled() {
            return Ok(());
        }
        let mut source = TeamsSlideSource::open(&self.target, cancelled)?;
        let preview_deadline = Instant::now() + PREVIEW_TIMEOUT;
        // Preview frames are transformed and published only in this loop, and never reach the
        // persistence code. Approval locks both the selected area and the preview's geometry.
        let crop = loop {
            if self.shared.is_cancelled() {
                return Ok(());
            }
            if let Some(crop) = self.shared.lock().crop {
                break crop;
            }
            if let Some(frame) = source.frame(None, cancelled)? {
                validate_frame(&frame, None)?;
                if fresh(frame.captured_at, Instant::now()) {
                    let preview = Arc::new(make_preview(&frame));
                    let mut state = self.shared.lock();
                    if !self.shared.is_cancelled() && state.crop.is_none() {
                        state.snapshot.preview = Some(preview);
                        state.snapshot.phase = TeamsSlidesPhase::SelectingRegion;
                    }
                }
            }
            if Instant::now() >= preview_deadline
                && self.shared.lock().snapshot.phase == TeamsSlidesPhase::Opening
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The selected window did not produce a preview.",
                ));
            }
            self.shared.wait(SAMPLE_INTERVAL);
        };
        // An unchanged Windows window might only produce a frame when capture starts.
        // The macOS snapshot API obtains a fresh scoped image with each request.
        #[cfg(windows)]
        let source = {
            drop(source);
            TeamsSlideSource::open(&self.target, cancelled)?
        };
        self.capture_cropped(crop, source)
    }

    fn capture_cropped(&self, crop: ApprovedCrop, mut source: TeamsSlideSource) -> io::Result<()> {
        let cancelled = &self.shared.cancelled;
        #[cfg(windows)]
        let mut opened_at = Instant::now();
        let mut latest = None;
        let mut stabilizer = Stabilizer::default();
        while !self.shared.is_cancelled() {
            if let Some(frame) = source.frame(Some(crop.region), cancelled)? {
                validate_frame(&frame, Some(crop))?;
                if fresh(frame.captured_at, Instant::now()) {
                    let signature = signature(&frame);
                    latest = Some((frame, signature));
                }
            }
            let now = Instant::now();
            let usable = latest
                .as_ref()
                .filter(|(frame, _)| fresh(frame.captured_at, now));
            let pin = {
                let mut state = self.shared.lock();
                if self.shared.is_cancelled() {
                    return Ok(());
                }
                state.snapshot.waiting_for_frame = usable.is_none();
                if state
                    .pin_requested_at
                    .is_some_and(|at| now.saturating_duration_since(at) >= PIN_TIMEOUT)
                {
                    state.pin_requested_at = None;
                    state.snapshot.pin_pending = false;
                    state.snapshot.pin_timed_out = true;
                }
                state.snapshot.pin_pending
            };
            if let Some((frame, signature)) = usable {
                if let Some(captured_at) =
                    stabilizer.candidate(signature, frame.captured_at, now, pin)
                {
                    let jpeg = encode_jpeg(frame)?;
                    match self.save(jpeg, captured_at, frame.captured_at, pin) {
                        Ok(()) => {
                            stabilizer.commit(signature);
                            let mut state = self.shared.lock();
                            state.snapshot.saved += 1;
                            if pin {
                                state.snapshot.pin_pending = false;
                                state.pin_requested_at = None;
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            stabilizer.pending = None;
                        }
                        Err(error) => return Err(error),
                    }
                }
            } else {
                latest = None;
                stabilizer.pending = None;
                #[cfg(windows)]
                {
                    // Some Windows sessions stop delivering frames when a window is idle.
                    // Reacquire the approved window at a bounded cadence while it is silent.
                    let delay = if pin {
                        FRESH_PIN_REOPEN_DELAY
                    } else {
                        FRESH_AUTO_REOPEN_DELAY
                    };
                    if now.duration_since(opened_at) >= delay {
                        drop(source);
                        source = TeamsSlideSource::open(&self.target, cancelled)?;
                        opened_at = Instant::now();
                    }
                }
            }
            self.shared.wait(SAMPLE_INTERVAL);
        }
        Ok(())
    }

    fn save(
        &self,
        jpeg: Vec<u8>,
        captured_at: Instant,
        fresh_at: Instant,
        pinned: bool,
    ) -> io::Result<()> {
        let (ack, result) = mpsc::channel();
        self.control
            .send(Control::SaveTeamsSlide(SaveSlide {
                shared: Arc::clone(&self.shared),
                source: presentation_provider(&self.target),
                jpeg,
                captured_at,
                fresh_at,
                pinned,
                ack,
            }))
            .map_err(|_| stopped())?;
        while !self.shared.is_cancelled() {
            match result.recv_timeout(Duration::from_millis(25)) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Disconnected) => return Err(stopped()),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        Err(stopped())
    }
}

pub(super) struct SaveSlide {
    pub(super) shared: Arc<SlideSession>,
    pub(super) source: String,
    pub(super) jpeg: Vec<u8>,
    pub(super) captured_at: Instant,
    pub(super) fresh_at: Instant,
    pub(super) pinned: bool,
    pub(super) ack: Sender<io::Result<()>>,
}

fn presentation_provider(target: &CaptureWindow) -> String {
    if target.application() == "Microsoft Teams" {
        "Teams desktop".to_owned()
    } else {
        format!("{} window", target.application())
    }
}

pub(super) fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Presentation capture stopped.")
}

pub(super) fn fresh(captured_at: Instant, now: Instant) -> bool {
    now.checked_duration_since(captured_at)
        .is_some_and(|age| age <= MAX_FRAME_AGE)
}

fn validate_frame(frame: &SlideFrame, crop: Option<ApprovedCrop>) -> io::Result<()> {
    let expected = if let Some(crop) = crop {
        if crop.size != frame.source_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The selected window changed size. Choose its presentation area again.",
            ));
        }
        let pixels = crop.region.pixels(crop.size.0, crop.size.1)?;
        (pixels.width, pixels.height)
    } else {
        frame.source_size
    };
    let pixels = u64::from(frame.width) * u64::from(frame.height);
    if expected != (frame.width, frame.height)
        || pixels == 0
        || pixels > 33_554_432
        || frame.bgra.len() as u64 != pixels * 4
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The selected window returned an unexpected picture region.",
        ));
    }
    Ok(())
}

fn make_preview(frame: &SlideFrame) -> TeamsSlidePreview {
    let factor = (720.0 / f64::from(frame.width))
        .min(390.0 / f64::from(frame.height))
        .min(1.0);
    let width = (f64::from(frame.width) * factor).round().max(1.0) as u32;
    let height = (f64::from(frame.height) * factor).round().max(1.0) as u32;
    let mut bgra = Vec::with_capacity(width as usize * height as usize * 4);
    sample_pixels(frame, width, height, |pixel| {
        bgra.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255])
    });
    TeamsSlidePreview {
        width,
        height,
        bgra,
        source_size: frame.source_size,
    }
}

fn sample_pixels(frame: &SlideFrame, width: u32, height: u32, mut sample: impl FnMut(&[u8])) {
    for y in 0..height {
        let row = (u64::from(y) * u64::from(frame.height) / u64::from(height)) as usize
            * frame.width as usize;
        for x in 0..width {
            let column = (u64::from(x) * u64::from(frame.width) / u64::from(width)) as usize;
            let start = (row + column) * 4;
            sample(&frame.bgra[start..start + 4]);
        }
    }
}

fn signature(frame: &SlideFrame) -> Vec<u8> {
    let mut signature = Vec::with_capacity(96 * 54 * 3);
    sample_pixels(frame, 96, 54, |pixel| {
        signature.extend_from_slice(&pixel[..3])
    });
    signature
}

fn encode_jpeg(frame: &SlideFrame) -> io::Result<Vec<u8>> {
    let mut rgb = Vec::with_capacity(frame.bgra.len() / 4 * 3);
    for pixel in frame.bgra.as_chunks::<4>().0 {
        rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
    }
    let image = RgbImage::from_raw(frame.width, frame.height, rgb)
        .ok_or_else(|| io::Error::other("Invalid presentation image."))?;
    let image = if image.width().max(image.height()) > 1920 {
        let scale = 1920.0 / f64::from(image.width().max(image.height()));
        let width = (f64::from(image.width()) * scale).round().max(1.0) as u32;
        let height = (f64::from(image.height()) * scale).round().max(1.0) as u32;
        image::imageops::resize(&image, width, height, FilterType::Triangle)
    } else {
        image
    };
    let mut output = Vec::new();
    JpegEncoder::new_with_quality(&mut output, 88)
        .encode(
            image.as_raw(),
            image.width(),
            image.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(io::Error::other)?;
    if output.len() > MAX_SLIDE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The cropped presentation image is too large.",
        ));
    }
    Ok(output)
}

#[derive(Default)]
struct Stabilizer {
    committed: Option<Vec<u8>>,
    pending: Option<(Vec<u8>, Instant, Instant)>,
}

impl Stabilizer {
    fn candidate(
        &mut self,
        current: &[u8],
        captured_at: Instant,
        now: Instant,
        pin: bool,
    ) -> Option<Instant> {
        if pin {
            return Some(captured_at);
        }
        if self
            .committed
            .as_deref()
            .is_some_and(|committed| similar(committed, current))
        {
            self.pending = None;
            return None;
        }
        if let Some((pending, first_frame, seen)) = &self.pending
            && similar(pending, current)
        {
            return (now.duration_since(*seen) >= SAMPLE_INTERVAL).then_some(*first_frame);
        }
        self.pending = Some((current.to_vec(), captured_at, now));
        None
    }

    fn commit(&mut self, current: &[u8]) {
        self.committed = Some(current.to_vec());
        self.pending = None;
    }
}

fn similar(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .filter(|(a, b)| a.abs_diff(**b) > 15)
            .take(left.len() / 125 + 1)
            .count()
            <= left.len() / 125
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_unstable_changes_and_pins_a_fresh_duplicate() {
        let now = Instant::now();
        let first = vec![10; 150];
        let second = vec![100; 150];
        let mut slides = Stabilizer::default();
        assert_eq!(slides.candidate(&first, now, now, false), None);
        assert_eq!(slides.candidate(&second, now, now, false), None);
        assert_eq!(
            slides.candidate(&second, now, now + SAMPLE_INTERVAL, false),
            Some(now)
        );
        slides.commit(&second);
        assert_eq!(
            slides.candidate(&second, now, now + SAMPLE_INTERVAL, false),
            None
        );
        assert_eq!(
            slides.candidate(&second, now, now + SAMPLE_INTERVAL, true),
            Some(now)
        );
        assert!(!fresh(now, now + MAX_FRAME_AGE + Duration::from_millis(1)));
    }

    #[test]
    fn confirming_clears_the_preview_and_validates_reopened_window_geometry() {
        let shared = Arc::new(SlideSession::default());
        let handle = TeamsSlides(Arc::clone(&shared));
        let crop = SlideRegion::new(0.0, 0.0, 0.5, 0.5).unwrap();
        assert!(handle.confirm(crop).is_err());
        let preview = SlideFrame {
            width: 4,
            height: 4,
            source_size: (4, 4),
            bgra: vec![0; 64],
            captured_at: Instant::now(),
        };
        let mut state = shared.lock();
        state.snapshot.phase = TeamsSlidesPhase::SelectingRegion;
        state.snapshot.preview = Some(Arc::new(make_preview(&preview)));
        drop(state);
        handle.confirm(crop).unwrap();
        assert!(handle.snapshot().preview.is_none());
        handle.pin().unwrap();
        let approved = shared.lock().crop.unwrap();
        assert!(validate_frame(&preview, Some(approved)).is_err());
        let cropped = SlideFrame {
            width: 2,
            height: 2,
            source_size: (4, 4),
            bgra: vec![0; 16],
            captured_at: Instant::now(),
        };
        validate_frame(&cropped, Some(approved)).unwrap();
        let resized = SlideFrame {
            source_size: (6, 6),
            ..cropped
        };
        assert!(validate_frame(&resized, Some(approved)).is_err());
        drop(handle);
        assert!(shared.is_cancelled());
    }
}
