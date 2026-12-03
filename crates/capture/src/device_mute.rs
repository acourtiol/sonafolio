use std::{sync::mpsc::Receiver, time::Instant};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

#[cfg(any(windows, target_os = "macos"))]
type Report = std::sync::Arc<dyn Fn(Option<bool>) + Send + Sync + 'static>;

#[derive(Clone, Copy, Debug)]
pub struct DeviceMuteUpdate {
    pub observed_at: Instant,
    /// None means the device can no longer be read or its mute state is unknown.
    pub muted: Option<bool>,
}

pub(super) struct DeviceMuteWatch {
    #[cfg(any(windows, target_os = "macos"))]
    _native: platform::Watch,
    updates: Receiver<DeviceMuteUpdate>,
}

impl DeviceMuteWatch {
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn start(id: &str) -> Option<Self> {
        use cpal::{DeviceId, HostId};
        use std::sync::{
            Arc,
            atomic::{AtomicU8, Ordering},
            mpsc,
        };

        #[cfg(windows)]
        let expected = HostId::Wasapi;
        #[cfg(target_os = "macos")]
        let expected = HostId::CoreAudio;

        let device = id.parse::<DeviceId>().ok()?;
        if device.host() != expected {
            return None;
        }
        let (sender, updates) = mpsc::channel();
        let previous = AtomicU8::new(0);
        let report: Report = Arc::new(move |muted| {
            // Native adapters report in observation order. Suppress repeated notifications
            // such as a volume change carrying the same mute state.
            let current = muted.map_or(0, |muted| 1 + u8::from(muted));
            if previous.swap(current, Ordering::Relaxed) != current {
                let _ = sender.send(DeviceMuteUpdate {
                    observed_at: Instant::now(),
                    muted,
                });
            }
        });
        let native = platform::watch(device.id(), report)?;
        Some(Self {
            _native: native,
            updates,
        })
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    pub(super) fn start(_: &str) -> Option<Self> {
        None
    }

    pub(super) fn updates(&self) -> impl Iterator<Item = DeviceMuteUpdate> + '_ {
        self.updates.try_iter()
    }
}
