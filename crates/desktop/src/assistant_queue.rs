use crate::{Reader, appearance::Language};
use gpui::{AppContext, AsyncApp, WeakEntity};
use localscribe_assistant::SummaryError;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Waiting {
    Recording,
    SavingRecording,
    AnotherJob,
}

impl Waiting {
    pub fn label(self, locale: Language) -> &'static str {
        match self {
            Self::Recording => locale.pick(
                "Waiting for recording to finish…",
                "En attente de la fin de l’enregistrement…",
            ),
            Self::SavingRecording => locale.pick(
                "Waiting for the recording to save…",
                "En attente de la sauvegarde de l’enregistrement…",
            ),
            Self::AnotherJob => locale.pick(
                "Waiting for another analysis to finish…",
                "En attente de la fin d’une autre analyse…",
            ),
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct AssistantQueue(Arc<Mutex<QueueState>>);

#[derive(Default)]
struct QueueState {
    pending: VecDeque<Arc<Cancellation>>,
    running: Option<Arc<Cancellation>>,
}

#[derive(Default)]
struct Cancellation {
    flag: Arc<AtomicBool>,
    interrupted_by_recording: AtomicBool,
}

pub(super) struct JobHandle(Arc<Cancellation>);

impl JobHandle {
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0.flag)
    }

    pub fn matches(&self, flag: &Arc<AtomicBool>) -> bool {
        Arc::ptr_eq(&self.0.flag, flag)
    }

    pub fn cancel(&self) {
        self.0.flag.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.flag.load(Ordering::Acquire)
    }

    pub fn interrupted_by_recording(&self) -> bool {
        self.0.interrupted_by_recording.load(Ordering::Acquire)
    }
}

impl Drop for JobHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(super) struct Ticket {
    queue: AssistantQueue,
    job: Arc<Cancellation>,
}

impl AssistantQueue {
    fn state(&self) -> MutexGuard<'_, QueueState> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn request(&self) -> (JobHandle, Ticket) {
        self.enqueue(false)
    }

    /// Requests work that must precede queued assistant jobs without interrupting running work.
    pub fn request_front(&self) -> (JobHandle, Ticket) {
        self.enqueue(true)
    }

    fn enqueue(&self, front: bool) -> (JobHandle, Ticket) {
        let job = Arc::new(Cancellation::default());
        if front {
            self.state().pending.push_front(Arc::clone(&job));
        } else {
            self.state().pending.push_back(Arc::clone(&job));
        }
        (
            JobHandle(Arc::clone(&job)),
            Ticket {
                queue: self.clone(),
                job,
            },
        )
    }

    pub fn has_work(&self) -> bool {
        let state = self.state();
        state.running.is_some() || !state.pending.is_empty()
    }

    pub fn interrupt_for_recording(&self) {
        if let Some(job) = &self.state().running
            && !job.flag.load(Ordering::Acquire)
        {
            job.interrupted_by_recording.store(true, Ordering::Release);
            job.flag.store(true, Ordering::Release);
        }
    }
}

impl Ticket {
    fn try_start(&self, blocked_by: Option<Waiting>) -> Result<Option<Waiting>, SummaryError> {
        let mut state = self.queue.state();
        if self.job.flag.load(Ordering::Acquire) {
            return Err(SummaryError::Cancelled);
        }
        if let Some(waiting) = blocked_by {
            return Ok(Some(waiting));
        }
        if state.running.is_some()
            || !state
                .pending
                .front()
                .is_some_and(|head| Arc::ptr_eq(head, &self.job))
        {
            return Ok(Some(Waiting::AnotherJob));
        }
        state.running = state.pending.pop_front();
        Ok(None)
    }

    /// Acquisition and capture transitions both run on the foreground app thread.
    /// The ticket owns the slot until the background operation returns.
    pub async fn run<T: Send + 'static>(
        self,
        reader: &WeakEntity<Reader>,
        cx: &AsyncApp,
        mut status: impl FnMut(Option<Waiting>),
        work: impl FnOnce(Arc<AtomicBool>) -> Result<T, SummaryError> + Send + 'static,
    ) -> Result<T, SummaryError> {
        let mut previous = None;
        loop {
            let waiting = reader
                .read_with(cx, |reader, _| {
                    let blocked_by = reader.recording.assistant_wait().or_else(|| {
                        reader
                            .speaker_detection_running()
                            .then_some(Waiting::AnotherJob)
                    });
                    self.try_start(blocked_by)
                })
                .map_err(|_| SummaryError::Cancelled)??;
            if waiting != previous {
                status(waiting);
                previous = waiting;
            }
            if waiting.is_none() {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
        }
        let flag = Arc::clone(&self.job.flag);
        cx.background_spawn(async move {
            if flag.load(Ordering::Acquire) {
                return Err(SummaryError::Cancelled);
            }
            work(flag)
        })
        .await
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut state = self.queue.state();
        if state
            .running
            .as_ref()
            .is_some_and(|running| Arc::ptr_eq(running, &self.job))
        {
            state.running = None;
        } else {
            state
                .pending
                .retain(|pending| !Arc::ptr_eq(pending, &self.job));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_interrupts_only_running_work_and_keeps_queue_order_until_saved() {
        let queue = AssistantQueue::default();
        let (active, first) = queue.request();
        let (waiting, second) = queue.request();
        let (_next, third) = queue.request();
        assert!(first.try_start(None).unwrap().is_none());
        assert!(matches!(
            second.try_start(None),
            Ok(Some(Waiting::AnotherJob))
        ));

        queue.interrupt_for_recording();
        assert!(active.is_cancelled() && active.interrupted_by_recording());
        assert!(!waiting.is_cancelled());
        assert!(matches!(
            second.try_start(Some(Waiting::Recording)),
            Ok(Some(Waiting::Recording))
        ));
        drop(first);
        assert!(matches!(
            second.try_start(Some(Waiting::SavingRecording)),
            Ok(Some(Waiting::SavingRecording))
        ));
        assert!(matches!(
            third.try_start(None),
            Ok(Some(Waiting::AnotherJob))
        ));
        assert!(second.try_start(None).unwrap().is_none());
        drop(second);
        assert!(third.try_start(None).unwrap().is_none());
        drop(third);
        assert!(!queue.has_work());
    }

    #[test]
    fn cancelling_or_leaving_a_waiting_job_releases_its_position() {
        let queue = AssistantQueue::default();
        let (cancelled, first) = queue.request();
        let (_waiting, second) = queue.request();
        cancelled.cancel();
        assert!(matches!(
            first.try_start(Some(Waiting::Recording)),
            Err(SummaryError::Cancelled)
        ));
        drop(first);
        assert!(second.try_start(None).unwrap().is_none());
        drop(second);
        assert!(!queue.has_work());
    }

    #[test]
    fn priority_work_precedes_waiting_jobs_but_does_not_interrupt_running_work() {
        let queue = AssistantQueue::default();
        let (_active, active_ticket) = queue.request();
        assert!(active_ticket.try_start(None).unwrap().is_none());
        let (_waiting, waiting_ticket) = queue.request();
        let (_priority, priority_ticket) = queue.request_front();
        assert!(matches!(
            priority_ticket.try_start(None),
            Ok(Some(Waiting::AnotherJob))
        ));
        drop(active_ticket);
        assert!(priority_ticket.try_start(None).unwrap().is_none());
        assert!(matches!(
            waiting_ticket.try_start(None),
            Ok(Some(Waiting::AnotherJob))
        ));
        drop(priority_ticket);
        assert!(waiting_ticket.try_start(None).unwrap().is_none());
        drop(waiting_ticket);
        assert!(!queue.has_work());
    }
}
