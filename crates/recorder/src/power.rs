use crate::Control;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender, SyncSender},
    },
    time::{Duration, SystemTime},
};

const SUSPEND_WAIT: Duration = Duration::from_millis(850);
const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);

/// A control handle for native OS notifications. It has no capture or UI ownership.
#[derive(Clone)]
pub struct PowerControl {
    pub(crate) commands: Sender<Control>,
    pub(crate) cancelled: Arc<AtomicBool>,
}

pub(crate) struct SleepRequest {
    pub(crate) time: SystemTime,
    pub(crate) saved: SyncSender<()>,
}

impl PowerControl {
    /// Ask the capture thread to stop input and checkpoint before the OS suspends.
    pub fn suspend(&self) {
        let (saved, wait_for_save) = mpsc::sync_channel(1);
        let request = SleepRequest {
            time: SystemTime::now(),
            saved,
        };
        if self.commands.send(Control::Pause(Some(request))).is_ok() {
            let _ = wait_for_save.recv_timeout(SUSPEND_WAIT);
        }
    }

    /// Only a recording paused for system sleep may automatically resume.
    pub fn resume(&self) {
        let _ = self.commands.send(Control::Resume { after_sleep: true });
    }

    /// Finalize what is already recorded within the available shutdown time. The
    /// recorder's saved recovery copy remains available if the OS terminates sooner.
    pub fn shutdown(&self) {
        self.cancelled.store(true, Ordering::Release);
        let (saved, wait_for_save) = mpsc::sync_channel(1);
        if self.commands.send(Control::StopForShutdown(saved)).is_ok() {
            let _ = wait_for_save.recv_timeout(SHUTDOWN_WAIT);
        }
    }
}

pub(crate) fn sleep_gap(started: SystemTime, resumed: SystemTime) -> String {
    let seconds = resumed
        .duration_since(started)
        .unwrap_or_default()
        .as_secs();
    format!("System sleep gap · {seconds} seconds. Recording was paused for sleep.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_notifications_request_a_checkpoint_and_cancel_shutdown_transcription() {
        let (commands, tasks) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = PowerControl {
            commands,
            cancelled: Arc::clone(&cancel),
        };
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let Ok(Control::Pause(Some(sleep))) = tasks.recv() else {
                    panic!("Expected a system sleep pause");
                };
                sleep.saved.send(()).unwrap();
                assert!(matches!(
                    tasks.recv(),
                    Ok(Control::Resume { after_sleep: true })
                ));
                let Ok(Control::StopForShutdown(saved)) = tasks.recv() else {
                    panic!("Expected a shutdown save");
                };
                saved.send(()).unwrap();
            });
            handle.suspend();
            handle.resume();
            handle.shutdown();
        });
        assert!(cancel.load(Ordering::Acquire));
    }

    #[test]
    fn sleep_disclosure_uses_wall_time_and_clamps_backwards_adjustment() {
        let before = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        assert!(sleep_gap(before, before + Duration::from_secs(71)).contains("71 seconds"));
        assert!(sleep_gap(before, SystemTime::UNIX_EPOCH).contains("0 seconds"));
    }
}
