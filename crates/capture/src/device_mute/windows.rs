use std::{
    io,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
};

use windows::{
    Win32::{
        Media::Audio::{
            AUDIO_VOLUME_NOTIFICATION_DATA,
            Endpoints::{
                IAudioEndpointVolume, IAudioEndpointVolumeCallback,
                IAudioEndpointVolumeCallback_Impl,
            },
            IMMDeviceEnumerator, MMDeviceEnumerator,
        },
        System::Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
        },
    },
    core::{HSTRING, implement},
};

use super::Report;

enum Message {
    Mute(bool),
    Stop,
}

/// A best-effort endpoint observer. Dropping it only signals its dedicated COM worker;
/// it deliberately does not join that worker because Core Audio teardown can hang.
pub(super) struct Watch {
    sender: Sender<Message>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.sender.send(Message::Stop);
    }
}

pub(super) fn watch(device_id: &str, report: Report) -> Option<Watch> {
    if device_id.is_empty() {
        return None;
    }

    let (sender, receiver) = mpsc::channel();
    let callback_sender = sender.clone();
    let device_id = device_id.to_owned();
    thread::Builder::new()
        .name("sonafolio-endpoint-mute".into())
        .spawn(move || {
            if run_worker(&device_id, &report, &receiver, callback_sender).is_err() {
                // A failed endpoint query is unknown, never an invented unmuted state.
                report(None);
            }
        })
        .ok()?;

    Some(Watch { sender })
}

fn run_worker(
    device_id: &str,
    report: &Report,
    receiver: &Receiver<Message>,
    sender: Sender<Message>,
) -> io::Result<()> {
    let _apartment = ComApartment::initialize()?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(windows_error)?;
    // The supplied value is the raw IMMDevice ID from CPAL. Do not silently follow a
    // default endpoint if that exact device has disappeared or cannot be opened.
    let device_id = HSTRING::from(device_id);
    let device = unsafe { enumerator.GetDevice(&device_id) }.map_err(windows_error)?;
    let volume: IAudioEndpointVolume =
        unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(windows_error)?;

    let callback: IAudioEndpointVolumeCallback = EndpointMuteCallback { sender }.into();
    unsafe {
        volume
            .RegisterControlChangeNotify(&callback)
            .map_err(windows_error)?;
    }

    // Register before reading, so changes during initialization are queued. Drain them
    // after GetMute; the newest notification takes precedence over that initial snapshot.
    let initial = unsafe { volume.GetMute() }
        .ok()
        .map(|muted| muted.as_bool());
    let (latest, stopped) = take_latest_notification(receiver);
    if stopped {
        unsafe {
            let _ = volume.UnregisterControlChangeNotify(&callback);
        }
        return Ok(());
    }
    let initial = latest.or(initial);
    report(initial);
    let mut last = initial;

    while let Ok(Message::Mute(muted)) = receiver.recv() {
        publish_change(report, &mut last, muted);
    }

    // Keep the callback and endpoint interface alive through unregister. This executes
    // on the same COM worker that registered them, outside the Core Audio callback.
    unsafe {
        let _ = volume.UnregisterControlChangeNotify(&callback);
    }
    Ok(())
}

fn take_latest_notification(receiver: &Receiver<Message>) -> (Option<bool>, bool) {
    let mut latest = None;
    loop {
        match receiver.try_recv() {
            Ok(Message::Mute(muted)) => latest = Some(muted),
            Ok(Message::Stop) | Err(TryRecvError::Disconnected) => return (latest, true),
            Err(TryRecvError::Empty) => return (latest, false),
        }
    }
}

fn publish_change(report: &Report, last: &mut Option<bool>, muted: bool) {
    if *last != Some(muted) {
        *last = Some(muted);
        report(Some(muted));
    }
}

#[implement(IAudioEndpointVolumeCallback)]
struct EndpointMuteCallback {
    sender: Sender<Message>,
}

impl IAudioEndpointVolumeCallback_Impl for EndpointMuteCallback_Impl {
    fn OnNotify(
        &self,
        notification: *mut AUDIO_VOLUME_NOTIFICATION_DATA,
    ) -> windows::core::Result<()> {
        // Core Audio owns this pointer only for the duration of OnNotify. Copy the mute
        // bit immediately, then enqueue it; no COM calls, waiting, or user code run here.
        let Some(notification) = (unsafe { notification.as_ref() }) else {
            return Ok(());
        };
        let _ = self
            .sender
            .send(Message::Mute(notification.bMuted.as_bool()));
        Ok(())
    }
}

struct ComApartment;

impl ComApartment {
    fn initialize() -> io::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(windows_error)?;
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn windows_error(error: windows::core::Error) -> io::Error {
    io::Error::other(format!("Core Audio endpoint mute watch: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, time::Duration};

    #[test]
    fn notification_forwards_mute_only_and_null_is_ignored() {
        let (sender, receiver) = mpsc::channel();
        let callback: IAudioEndpointVolumeCallback = EndpointMuteCallback { sender }.into();
        let mut notification = AUDIO_VOLUME_NOTIFICATION_DATA {
            bMuted: windows::core::BOOL(1),
            fMasterVolume: 0.75,
            ..Default::default()
        };

        unsafe { callback.OnNotify(&mut notification) }.unwrap();
        assert!(matches!(receiver.try_recv(), Ok(Message::Mute(true))));
        unsafe { callback.OnNotify(std::ptr::null_mut()) }.unwrap();
        assert!(matches!(receiver.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn volume_only_notifications_do_not_republish_same_mute_value() {
        let (sender, receiver) = mpsc::channel();
        let mut last = Some(false);
        let report: Report = std::sync::Arc::new(move |state| {
            let _ = sender.send(state);
        });

        publish_change(&report, &mut last, false);
        assert!(matches!(receiver.try_recv(), Err(TryRecvError::Empty)));
        publish_change(&report, &mut last, true);
        assert_eq!(receiver.try_recv().unwrap(), Some(true));
    }

    #[test]
    fn opt_in_real_endpoint_mute_read_is_read_only() {
        if std::env::var_os("SONAFOLIO_TEST_REAL_ENDPOINT_MUTE").is_none() {
            return;
        }

        let device_id = {
            let _apartment = ComApartment::initialize().expect("initialize test COM apartment");
            let enumerator = wasapi::DeviceEnumerator::new().expect("create Core Audio enumerator");
            let devices = enumerator
                .get_device_collection(wasapi::Direction::Capture)
                .expect("enumerate capture endpoints");
            assert!(devices.get_nbr_devices().expect("count endpoints") > 0);
            devices
                .get_device_at_index(0)
                .expect("open first capture endpoint")
                .get_id()
                .expect("read endpoint ID")
        };

        let (sender, receiver) = mpsc::channel();
        let report: Report = Arc::new(move |state| {
            let _ = sender.send(state);
        });
        let watch = watch(&device_id, report).expect("start endpoint mute observer");
        let state = receiver
            .recv_timeout(Duration::from_secs(3))
            .expect("receive initial read-only GetMute result");
        assert!(state.is_some(), "endpoint mute state should be readable");
        eprintln!(
            "read-only endpoint mute query succeeded (muted={})",
            state.unwrap()
        );
        drop(watch);
    }
}
