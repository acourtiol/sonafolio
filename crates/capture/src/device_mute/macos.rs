use std::ffi::c_void;
use std::mem::{size_of, size_of_val};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, Thread};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2_core_audio::{
    AudioObjectAddPropertyListenerBlock, AudioObjectGetPropertyData,
    AudioObjectGetPropertyDataSize, AudioObjectHasProperty, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectRemovePropertyListenerBlock, kAudioDevicePropertyMute,
    kAudioDevicePropertyStreamConfiguration, kAudioHardwarePropertyTranslateUIDToDevice,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioObjectSystemObject,
};
use objc2_core_audio_types::AudioBufferList;
use objc2_core_foundation::CFString;

use super::Report;

type ListenerBlock = RcBlock<dyn Fn(u32, NonNull<AudioObjectPropertyAddress>)>;

struct Registration {
    address: AudioObjectPropertyAddress,
    listener: ListenerBlock,
}

/// A listener for the actual Core Audio input device selected by CPAL.
///
/// The block owns the reporting closure and captures only the device's numeric
/// Core Audio ID. It does not retain a pointer into this object, so a queued
/// callback cannot dereference freed client data.
pub(super) struct Watch {
    shutdown: Arc<AtomicBool>,
    worker: Thread,
}

pub(super) fn watch(device_id: &str, report: Report) -> Option<Watch> {
    const STARTUP_TIMEOUT: Duration = Duration::from_millis(200);

    if device_id.is_empty() || device_id.len() > 1024 || device_id.contains('\0') {
        return None;
    }

    let shutdown = Arc::new(AtomicBool::new(false));
    let worker_shutdown = shutdown.clone();
    let device_id = device_id.to_owned();
    let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("localscribe-device-mute-watch".into())
        .spawn(move || run_watch(device_id, report, worker_shutdown, ready_sender))
        .ok()?;
    let worker_thread = worker.thread().clone();
    // Dropping the JoinHandle detaches the worker. Teardown must never wait for
    // a HAL call that has stalled inside Core Audio.
    drop(worker);

    match ready_receiver.recv_timeout(STARTUP_TIMEOUT) {
        Ok(true) | Err(mpsc::RecvTimeoutError::Timeout) => Some(Watch {
            shutdown,
            worker: worker_thread,
        }),
        Ok(false) | Err(mpsc::RecvTimeoutError::Disconnected) => {
            request_shutdown(&shutdown, &worker_thread);
            None
        }
    }
}

fn request_shutdown(shutdown: &AtomicBool, worker: &Thread) {
    shutdown.store(true, Ordering::Release);
    worker.unpark();
}

impl Drop for Watch {
    fn drop(&mut self) {
        request_shutdown(&self.shutdown, &self.worker);
    }
}

fn run_watch(
    device_id: String,
    report: Report,
    shutdown: Arc<AtomicBool>,
    ready: mpsc::SyncSender<bool>,
) {
    if shutdown.load(Ordering::Acquire) {
        let _ = ready.send(false);
        return;
    }
    let Some(device) = device_for_uid(&device_id) else {
        let _ = ready.send(false);
        return;
    };
    if shutdown.load(Ordering::Acquire) {
        let _ = ready.send(false);
        return;
    }

    let master = mute_address(kAudioObjectPropertyElementMain);
    let addresses = if has_property(device, master) {
        vec![master]
    } else {
        let Some(addresses) = channel_mute_addresses(device) else {
            let _ = ready.send(false);
            return;
        };
        addresses
    };
    if shutdown.load(Ordering::Acquire) {
        let _ = ready.send(false);
        return;
    }

    // A private serial queue ensures initial and subsequent reads are observed
    // in the same order, without doing Core Audio queries on the caller thread.
    let queue = DispatchQueue::new("com.localscribe.device-mute-watch", None);
    let active = Arc::new(AtomicBool::new(false));
    let mut registrations = Vec::with_capacity(addresses.len());

    for address in addresses {
        if shutdown.load(Ordering::Acquire) {
            unregister_all(device, &queue, &registrations);
            let _ = ready.send(false);
            return;
        }
        let callback_report = report.clone();
        let callback_shutdown = shutdown.clone();
        let callback_active = active.clone();
        let expected = address;
        let listener = RcBlock::new(
            move |count: u32, changed: NonNull<AudioObjectPropertyAddress>| {
                if !callback_active.load(Ordering::Acquire)
                    || callback_shutdown.load(Ordering::Acquire)
                {
                    return;
                }
                // Core Audio can include extra changed-property addresses in a
                // callback. Ignore them unless this exact registered selector is
                // among the changes.
                let changed =
                    unsafe { std::slice::from_raw_parts(changed.as_ptr(), count as usize) };
                if !changed.contains(&expected) {
                    return;
                }
                let state = read_mute(device);
                if !callback_shutdown.load(Ordering::Acquire) {
                    callback_report(state);
                }
            },
        );
        // Core Audio copies this block and keeps it until the corresponding
        // remove call. `listener` is also retained locally for that call.
        let result = unsafe {
            AudioObjectAddPropertyListenerBlock(
                device,
                NonNull::from(&address),
                Some(&queue),
                RcBlock::as_ptr(&listener),
            )
        };
        if result != 0 {
            let _ = ready.send(false);
            unregister_all(device, &queue, &registrations);
            return;
        }
        registrations.push(Registration { address, listener });
    }

    // Sample after all registrations succeed. Changes during setup are reflected
    // by this read or queued for the now-active listener.
    if shutdown.load(Ordering::Acquire) {
        unregister_all(device, &queue, &registrations);
        let _ = ready.send(false);
        return;
    }
    queue.exec_sync(|| {
        active.store(true, Ordering::Release);
        let state = read_mute(device);
        if !shutdown.load(Ordering::Acquire) {
            report(state);
        }
    });
    if shutdown.load(Ordering::Acquire) {
        unregister_all(device, &queue, &registrations);
        let _ = ready.send(false);
        return;
    }
    let _ = ready.send(true);

    while !shutdown.load(Ordering::Acquire) {
        thread::park();
    }
    unregister_all(device, &queue, &registrations);
}

fn unregister_all(device: AudioObjectID, queue: &DispatchQueue, registrations: &[Registration]) {
    for registration in registrations {
        // The exact address, queue, and block are paired with registration.
        // Remove waits out / invalidates future delivery before these blocks
        // are released as the Watch is dropped.
        unsafe {
            AudioObjectRemovePropertyListenerBlock(
                device,
                NonNull::from(&registration.address),
                Some(queue),
                RcBlock::as_ptr(&registration.listener),
            );
        }
    }
}

fn device_for_uid(uid: &str) -> Option<AudioObjectID> {
    let uid = CFString::from_str(uid);
    let mut address = AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyTranslateUIDToDevice,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut device: AudioObjectID = 0;
    let mut data_size = size_of::<AudioObjectID>() as u32;
    // The qualifier buffer contains a CFStringRef. Keep both that pointer
    // and its retained object alive through the synchronous query.
    let uid_ref: *const CFString = &*uid;
    let qualifier = std::ptr::from_ref(&uid_ref).cast::<c_void>();
    let result = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject as AudioObjectID,
            NonNull::from(&mut address),
            size_of::<*const CFString>() as u32,
            qualifier,
            NonNull::from(&mut data_size),
            NonNull::from(&mut device).cast(),
        )
    };
    (result == 0 && data_size as usize == size_of::<AudioObjectID>() && device != 0)
        .then_some(device)
}

fn mute_address(element: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: kAudioDevicePropertyMute,
        mScope: kAudioObjectPropertyScopeInput,
        mElement: element,
    }
}

fn has_property(device: AudioObjectID, mut address: AudioObjectPropertyAddress) -> bool {
    unsafe { AudioObjectHasProperty(device, NonNull::from(&mut address)) }
}

fn read_mute(device: AudioObjectID) -> Option<bool> {
    let master = mute_address(kAudioObjectPropertyElementMain);
    if has_property(device, master) {
        return read_mute_at(device, master);
    }

    let addresses = channel_mute_addresses(device)?;
    let mut values = Vec::with_capacity(addresses.len());
    for address in addresses {
        values.push(read_mute_at(device, address)?);
    }
    combine_channels(&values)
}

fn read_mute_at(device: AudioObjectID, mut address: AudioObjectPropertyAddress) -> Option<bool> {
    let mut value: u32 = 0;
    let mut data_size = size_of_val(&value) as u32;
    let result = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&mut address),
            0,
            std::ptr::null(),
            NonNull::from(&mut data_size),
            NonNull::from(&mut value).cast(),
        )
    };
    (result == 0 && data_size as usize == size_of_val(&value)).then_some(value != 0)
}

fn channel_mute_addresses(device: AudioObjectID) -> Option<Vec<AudioObjectPropertyAddress>> {
    let mut address = AudioObjectPropertyAddress {
        mSelector: kAudioDevicePropertyStreamConfiguration,
        mScope: kAudioObjectPropertyScopeInput,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut data_size = 0u32;
    let size_result = unsafe {
        AudioObjectGetPropertyDataSize(
            device,
            NonNull::from(&mut address),
            0,
            std::ptr::null(),
            NonNull::from(&mut data_size),
        )
    };
    let max_stream_config_bytes = size_of::<AudioBufferList>()
        .saturating_add(256 * size_of::<objc2_core_audio_types::AudioBuffer>());
    if size_result != 0
        || data_size < size_of::<AudioBufferList>() as u32
        || data_size as usize > max_stream_config_bytes
    {
        return None;
    }

    // `Vec<usize>` provides sufficient alignment for AudioBufferList. Validate
    // the flexible trailing array against the byte count Core Audio returned.
    let word_size = size_of::<usize>();
    let words_len = (data_size as usize).checked_add(word_size - 1)? / word_size;
    let mut storage = vec![0usize; words_len];
    let mut actual_size = data_size;
    let result = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&mut address),
            0,
            std::ptr::null(),
            NonNull::from(&mut actual_size),
            NonNull::new(storage.as_mut_ptr().cast::<c_void>())?,
        )
    };
    if result != 0
        || (actual_size as usize) < size_of::<AudioBufferList>()
        || (actual_size as usize) > storage.len().saturating_mul(word_size)
    {
        return None;
    }

    let list = storage.as_ptr().cast::<AudioBufferList>();
    let buffer_count = unsafe { (*list).mNumberBuffers as usize };
    let list_header = std::mem::offset_of!(AudioBufferList, mBuffers);
    let required = buffer_count
        .checked_mul(size_of::<objc2_core_audio_types::AudioBuffer>())?
        .checked_add(list_header)?;
    if buffer_count == 0 || required > actual_size as usize || buffer_count > 256 {
        return None;
    }

    let buffers = unsafe {
        std::slice::from_raw_parts(
            std::ptr::addr_of!((*list).mBuffers).cast::<objc2_core_audio_types::AudioBuffer>(),
            buffer_count,
        )
    };
    let channels = buffers.iter().try_fold(0u32, |total, buffer| {
        total.checked_add(buffer.mNumberChannels)
    })?;
    if channels == 0 || channels > 256 {
        return None;
    }

    let mut addresses = Vec::with_capacity(channels as usize);
    for channel in 1..=channels {
        let address = mute_address(channel);
        if !has_property(device, address) {
            return None;
        }
        addresses.push(address);
    }
    Some(addresses)
}

fn combine_channels(values: &[bool]) -> Option<bool> {
    if values.is_empty() {
        None
    } else {
        Some(values.iter().all(|muted| *muted))
    }
}

#[cfg(test)]
mod tests {
    use super::{combine_channels, device_for_uid};

    #[test]
    fn core_audio_can_read_a_uid_qualifier_for_an_unknown_device() {
        assert_eq!(
            device_for_uid("com.localscribe.test.unknown-input-device"),
            None
        );
    }

    #[test]
    fn channel_fallback_requires_every_active_channel() {
        assert_eq!(combine_channels(&[]), None);
        assert_eq!(combine_channels(&[true]), Some(true));
        assert_eq!(combine_channels(&[true, true]), Some(true));
        assert_eq!(combine_channels(&[true, false]), Some(false));
        assert_eq!(combine_channels(&[false, false]), Some(false));
    }
}
