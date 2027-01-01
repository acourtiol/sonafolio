//! On-demand microphone meter and explicit, volatile two-source setup preview.
use crate::{Reader, appearance::language, button};
use gpui::{Context, Role, div, prelude::*, relative};
use sonafolio_capture::{AudioSource, Capture, CaptureEvent, RemoteTarget};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

const TEST_DURATION: Duration = Duration::from_secs(10);
const CAPTURE_QUEUE: usize = 4;
const UI_POLL: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct MicrophoneTest {
    current: Option<Arc<Job>>,
    pub(super) offer_preview: bool,
    generation: u64,
}

struct Job {
    generation: u64,
    cancelled: AtomicBool,
    worker_done: AtomicBool,
    started: Instant,
    progress: Mutex<Progress>,
}

#[derive(Default)]
struct Progress {
    state: State,
    level: u8,
    device: Option<String>,
    fallback: bool,
    error: Option<String>,
    preview: Option<[String; 2]>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    Starting,
    Listening,
    Decoding,
    Stopping,
    Finished,
    Cancelled,
    TimedOut,
    Failed,
}

impl MicrophoneTest {
    fn active(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|job| !job.worker_done.load(Ordering::Acquire))
    }

    fn cancel(&self) {
        if let Some(job) = &self.current {
            job.cancelled.store(true, Ordering::Release);
            let mut progress = job
                .progress
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if matches!(
                progress.state,
                State::Starting | State::Listening | State::Decoding
            ) {
                progress.state = State::Stopping;
            }
        }
    }
}

impl Drop for MicrophoneTest {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Reader {
    pub(super) fn microphone_test_running(&self) -> bool {
        self.microphone_test.active()
    }

    pub(super) fn start_microphone_test(
        &mut self,
        requested: Option<String>,
        config: Option<sonafolio_speech::Configuration>,
        cx: &mut Context<Self>,
    ) {
        if self.microphone_test.active()
            || self.onboarding.is_some()
            || self.recording.busy_with_audio()
        {
            return;
        }

        self.microphone_test.generation = self.microphone_test.generation.wrapping_add(1);
        let job = Arc::new(Job {
            generation: self.microphone_test.generation,
            cancelled: AtomicBool::new(false),
            worker_done: AtomicBool::new(false),
            started: Instant::now(),
            progress: Mutex::new(Progress::default()),
        });
        self.microphone_test.current = Some(Arc::clone(&job));

        let worker_job = Arc::clone(&job);
        let spawn = thread::Builder::new()
            .name("sonafolio-microphone-test".into())
            .spawn(move || run_test(worker_job, requested, config));
        if let Err(error) = spawn {
            let mut progress = job
                .progress
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            progress.state = State::Failed;
            progress.error = Some(error.to_string());
            job.worker_done.store(true, Ordering::Release);
        }

        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor().timer(UI_POLL).await;
                let still_current = reader
                    .update(cx, |reader, cx| {
                        let current =
                            reader
                                .microphone_test
                                .current
                                .as_ref()
                                .is_some_and(|current| {
                                    current.generation == job.generation
                                        && Arc::ptr_eq(current, &job)
                                });
                        if !current {
                            return false;
                        }

                        if job.started.elapsed() >= TEST_DURATION
                            && !job.worker_done.load(Ordering::Acquire)
                        {
                            let mut progress = job
                                .progress
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            if progress.state == State::Starting {
                                job.cancelled.store(true, Ordering::Release);
                                progress.state = State::TimedOut;
                            }
                        }
                        cx.notify();
                        !job.worker_done.load(Ordering::Acquire)
                    })
                    .unwrap_or(false);
                if !still_current {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn stop_microphone_test(&mut self, cx: &mut Context<Self>) {
        self.microphone_test.cancel();
        cx.notify();
    }

    pub(super) fn microphone_test_action(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        match &self.microphone_test.current {
            None => button(
                "start-microphone-test",
                locale.text("test-microphone").into(),
                Reader::start_default_microphone_test,
                cx,
            ),
            Some(job) if job.worker_done.load(Ordering::Acquire) => button(
                "restart-microphone-test",
                locale.text("test-again").into(),
                Reader::start_default_microphone_test,
                cx,
            ),
            Some(_) => button(
                "stop-microphone-test",
                locale.text("stop-test").into(),
                Reader::stop_microphone_test,
                cx,
            ),
        }
    }

    pub(super) fn microphone_test_details(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let locale = language(cx);
        let job = self.microphone_test.current.as_ref()?;
        let progress = job
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut section = div().id("microphone-test").flex().flex_col().gap_2();
        let status: String = match progress.state {
            State::Decoding => locale.text("audio-check-decoding").into(),
            State::Starting => locale.text("opening-the-microphone").into(),
            State::Listening => locale.text("speak-to-check-the-live-level-no").into(),
            State::Stopping => locale.text("stopping-microphone-test").into(),
            State::Finished => locale
                .text("microphone-test-finished-no-audio-was-saved")
                .into(),
            State::Cancelled => locale.text("microphone-test-stopped").into(),
            State::TimedOut => locale
                .text("microphone-test-timed-out-waiting-for-the")
                .into(),
            State::Failed => locale.message(
                "could-not-test-the-microphone",
                &[(
                    "value1",
                    (progress.error.as_deref().unwrap_or("")).to_string(),
                )],
            ),
        };
        section = section.child(
            div()
                .id("microphone-test-status")
                .role(if progress.state == State::Failed {
                    Role::Alert
                } else {
                    Role::Status
                })
                .aria_label(status.clone())
                .text_sm()
                .child(status),
        );
        if let Some(preview) = &progress.preview {
            for (label, text) in ["playback-microphone", "meeting-audio"]
                .into_iter()
                .zip(preview)
            {
                section = section
                    .child(div().text_sm().child(locale.text(label)))
                    .child(div().text_sm().child(if text.is_empty() {
                        locale.text("audio-check-empty").to_owned()
                    } else {
                        text.clone()
                    }));
            }
        }
        if let Some(device) = &progress.device {
            let device_note = if progress.fallback {
                locale.message(
                    "using-the-requested-device-was-unavailable",
                    &[("device", (device).to_string())],
                )
            } else {
                locale.message("microphone", &[("device", (device).to_string())])
            };
            section = section.child(div().text_xs().child(device_note));
        }
        if progress.state == State::Listening {
            let meter_label = locale.text("input-level");
            let palette = crate::appearance::colors(cx);
            section = section.child(
                div()
                    .id("microphone-test-level")
                    .role(Role::Meter)
                    .aria_label(format!("{meter_label} {}%", progress.level))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_xs().child(meter_label))
                    .child(
                        div()
                            .flex_1()
                            .h_2()
                            .rounded_full()
                            .bg(palette.selected)
                            .child(
                                div()
                                    .w(relative(f32::from(progress.level) / 100.0))
                                    .h_full()
                                    .rounded_full()
                                    .bg(palette.accent),
                            ),
                    ),
            );
        }
        Some(section)
    }

    pub(super) fn setup_audio_check(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.microphone_test.offer_preview || self.recording.busy_with_audio() {
            return None;
        }
        let locale = language(cx);
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(locale.text("audio-check-instructions"));
        if self.microphone_test_running() {
            panel = panel.child(self.microphone_test_action(cx));
        } else {
            panel = panel.child(
                crate::controls::action_row()
                    .child(button(
                        "setup-test-sources",
                        locale.text("audio-check-start").into(),
                        Reader::start_setup_preview,
                        cx,
                    ))
                    .child(button(
                        "dismiss-test-sources",
                        locale.text("close").into(),
                        |reader, cx| {
                            reader.microphone_test.offer_preview = false;
                            reader.microphone_test.current = None;
                            cx.notify();
                        },
                        cx,
                    )),
            );
        }
        Some(
            panel
                .children(self.microphone_test_details(cx))
                .into_any_element(),
        )
    }

    fn start_setup_preview(&mut self, cx: &mut Context<Self>) {
        match self.recording.configuration_for(language(cx), true) {
            Ok(Some(mut config)) => {
                config.timeout = config.timeout.min(Duration::from_secs(20));
                self.start_microphone_test(
                    self.recording.selected_microphone_id(),
                    Some(config),
                    cx,
                );
            }
            Ok(None) => {
                self.status = language(cx).text("audio-check-needs-model").into();
                cx.notify();
            }
            Err(error) => {
                self.status = error;
                cx.notify();
            }
        }
    }

    fn start_default_microphone_test(&mut self, cx: &mut Context<Self>) {
        self.start_microphone_test(self.recording.selected_microphone_id(), None, cx);
    }
}

fn run_test(
    job: Arc<Job>,
    requested: Option<String>,
    config: Option<sonafolio_speech::Configuration>,
) {
    let target = if config.is_some() {
        RemoteTarget::System
    } else {
        RemoteTarget::None
    };
    let mut tracks = [
        sonafolio_recorder::AudioCheck::default(),
        sonafolio_recorder::AudioCheck::default(),
    ];
    if job.cancelled.load(Ordering::Acquire) {
        finish_capture(&job);
        return;
    }
    let (sender, receiver) = mpsc::sync_channel(CAPTURE_QUEUE);
    let capture = Capture::start_with_target_and_microphone(target, requested.as_deref(), sender);
    let (capture, selected) = match capture {
        Ok(result) => result,
        Err(error) => {
            let mut progress = job
                .progress
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if !job.cancelled.load(Ordering::Acquire) {
                progress.state = State::Failed;
                progress.error = Some(error.to_string());
            } else if progress.state == State::Stopping {
                progress.state = State::Cancelled;
            }
            job.worker_done.store(true, Ordering::Release);
            return;
        }
    };
    if job.cancelled.load(Ordering::Acquire) {
        drop(capture);
        finish_capture(&job);
        return;
    }
    {
        let mut progress = job
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        progress.state = State::Listening;
        progress.device = Some(selected.actual.display_name);
        progress.fallback = selected.fell_back_to_default;
    }

    let listening = Instant::now();
    let mut level = 0;
    while !job.cancelled.load(Ordering::Acquire) && listening.elapsed() < TEST_DURATION {
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(CaptureEvent::Packet(packet)) => {
                if config.is_some() {
                    let i = usize::from(packet.source == AudioSource::System);
                    tracks[i].push(packet.sample_rate, &packet.samples);
                }
                if packet.source != AudioSource::Microphone {
                    continue;
                }
                level = meter_level(&packet.samples, level);
                job.progress
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .level = level;
            }
            Ok(CaptureEvent::Fault { source, message })
                if source == AudioSource::Microphone || config.is_some() =>
            {
                let mut progress = job
                    .progress
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                progress.state = State::Failed;
                progress.error = Some(message);
                break;
            }
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                let mut progress = job
                    .progress
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                progress.state = State::Failed;
                progress.error = Some("The audio stream closed unexpectedly.".to_owned());
                break;
            }
        }
    }

    drop(capture);
    if let Some(config) = config
        && !job.cancelled.load(Ordering::Acquire)
        && job.progress.lock().unwrap_or_else(|e| e.into_inner()).state == State::Listening
    {
        job.progress.lock().unwrap_or_else(|e| e.into_inner()).state = State::Decoding;
        let mut transcriber = sonafolio_speech::Transcriber::new(&config);
        let mut preview = [String::new(), String::new()];
        for (track, result) in tracks.into_iter().zip(&mut preview) {
            if job.cancelled.load(Ordering::Acquire) {
                break;
            }
            match track.preview(&mut transcriber, &job.cancelled) {
                Ok(text) => *result = text,
                Err(error) => {
                    let mut progress = job.progress.lock().unwrap_or_else(|e| e.into_inner());
                    if !job.cancelled.load(Ordering::Acquire) {
                        progress.state = State::Failed;
                        progress.error = Some(error.to_string());
                    }
                    break;
                }
            }
        }
        let mut progress = job.progress.lock().unwrap_or_else(|e| e.into_inner());
        if progress.state == State::Decoding && !job.cancelled.load(Ordering::Acquire) {
            progress.preview = Some(preview);
        }
    }
    finish_capture(&job);
}

fn finish_capture(job: &Job) {
    let mut progress = job
        .progress
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if matches!(
        progress.state,
        State::Listening | State::Starting | State::Stopping | State::Decoding
    ) {
        progress.state = if job.cancelled.load(Ordering::Acquire) {
            State::Cancelled
        } else {
            State::Finished
        };
    }
    job.worker_done.store(true, Ordering::Release);
}

fn meter_level(samples: &[f32], previous: u8) -> u8 {
    let peak = samples
        .iter()
        .copied()
        .filter(|sample| sample.is_finite())
        .map(f32::abs)
        .fold(0.0_f32, f32::max)
        .clamp(0.0, 1.0);
    let instantaneous = (peak * 100.0).round() as u8;
    if instantaneous >= previous {
        instantaneous
    } else {
        (u16::from(previous) * 7 / 10) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_uses_bounded_peak_and_decays_without_retaining_samples() {
        assert_eq!(meter_level(&[0.0, f32::NAN], 0), 0);
        assert_eq!(meter_level(&[0.25, -0.5], 0), 50);
        assert_eq!(meter_level(&[2.0], 10), 100);
        assert_eq!(meter_level(&[0.0], 100), 70);
    }

    #[test]
    fn stopping_becomes_cancelled_after_the_capture_is_closed() {
        let job = Job {
            generation: 1,
            cancelled: AtomicBool::new(true),
            worker_done: AtomicBool::new(false),
            started: Instant::now(),
            progress: Mutex::new(Progress {
                state: State::Stopping,
                ..Progress::default()
            }),
        };
        finish_capture(&job);
        assert!(job.worker_done.load(Ordering::Acquire));
        assert!(job.progress.lock().unwrap().state == State::Cancelled);
    }
}
