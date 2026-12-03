use crate::system_power::{PowerEvent, SystemPowerEvents};
use localscribe_recorder::{PowerControl, Recording};
use std::sync::{Arc, Mutex};

pub(super) struct PowerBridge {
    _events: SystemPowerEvents,
    recording: Arc<Mutex<Option<PowerControl>>>,
}

impl PowerBridge {
    pub(super) fn new() -> std::io::Result<Self> {
        let recording = Arc::new(Mutex::new(None::<PowerControl>));
        let active = Arc::clone(&recording);
        let events = SystemPowerEvents::new(Arc::new(move |event| {
            let control = active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(control) = control {
                match event {
                    PowerEvent::Suspend => control.suspend(),
                    PowerEvent::Resume => control.resume(),
                    PowerEvent::Shutdown => control.shutdown(),
                }
            }
        }))?;
        Ok(Self {
            _events: events,
            recording,
        })
    }

    pub(super) fn track(&self, recording: Option<&Recording>) {
        *self
            .recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            recording.map(Recording::power_control);
    }
}
