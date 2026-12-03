//! Private, unmuted Core Audio output taps for macOS 15 and later.
use super::{AudioSource, CaptureEvent, CapturePacket, ProcessChoice, error};
use block2::RcBlock;
use objc2::{AnyThread, rc::autoreleasepool};
use objc2_app_kit::NSRunningApplication;
use objc2_core_audio::*;
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
    kAudioFormatFlagIsFloat, kAudioFormatLinearPCM,
};
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFRetained, CFString, CFType};
use objc2_foundation::{NSArray, NSNumber, NSString, NSUUID};
use std::{
    ffi::CStr,
    io,
    mem::MaybeUninit,
    ptr::{self, NonNull},
    slice,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

const MEETING_APPS: &[(&str, &str)] = &[
    ("us.zoom.xos", "Zoom"),
    ("Cisco-Systems.Spark", "Webex"),
    ("com.cisco.webexmeetingsapp", "Webex Meetings"),
];

pub(super) fn running_processes() -> Vec<ProcessChoice> {
    autoreleasepool(|_| {
        let mut processes = Vec::new();
        for &(bundle, name) in MEETING_APPS {
            let bundle = NSString::from_str(bundle);
            for app in
                NSRunningApplication::runningApplicationsWithBundleIdentifier(&bundle).to_vec()
            {
                if let Ok(pid @ 1..) = u32::try_from(app.processIdentifier()) {
                    processes.push(ProcessChoice {
                        pid,
                        name: name.into(),
                    });
                }
            }
        }
        processes.sort_unstable_by_key(|process| process.pid);
        processes.dedup_by_key(|process| process.pid);
        processes
    })
}

pub(super) struct Tap {
    tap: AudioObjectID,
    aggregate: AudioObjectID,
    io_proc: AudioDeviceIOProcID,
    started: bool,
}

impl Tap {
    pub(super) fn start(
        pid: Option<u32>,
        epoch: Instant,
        sender: SyncSender<CaptureEvent>,
    ) -> io::Result<Self> {
        autoreleasepool(|_| Self::open(pid, epoch, sender))
    }

    fn open(
        pid: Option<u32>,
        epoch: Instant,
        sender: SyncSender<CaptureEvent>,
    ) -> io::Result<Self> {
        let mut capture = Self {
            tap: kAudioObjectUnknown as AudioObjectID,
            aggregate: kAudioObjectUnknown as AudioObjectID,
            io_proc: None,
            started: false,
        };
        let objects = match pid {
            Some(pid) => vec![NSNumber::new_u32(process_object(pid)?)],
            None => process_object(std::process::id())
                .ok()
                .map(NSNumber::new_u32)
                .into_iter()
                .collect(),
        };
        let objects = NSArray::from_retained_slice(&objects);
        // SAFETY: The object list contains Core Audio IDs, and both initializers copy it.
        let description = unsafe {
            if pid.is_some() {
                CATapDescription::initMonoMixdownOfProcesses(CATapDescription::alloc(), &objects)
            } else {
                CATapDescription::initMonoGlobalTapButExcludeProcesses(
                    CATapDescription::alloc(),
                    &objects,
                )
            }
        };
        // SAFETY: The description is retained here and no other thread can access it.
        let tap_uid = unsafe {
            description.setPrivate(true);
            description.setMuteBehavior(CATapMuteBehavior::Unmuted);
            check(
                AudioHardwareCreateProcessTap(Some(&description), &mut capture.tap),
                "Could not create the meeting audio tap",
            )?;
            CFString::from_str(&description.UUID().UUIDString().to_string())
        };
        let sub_tap = dictionary(&[
            (kAudioSubTapUIDKey, tap_uid.as_ref()),
            (
                kAudioSubTapDriftCompensationKey,
                CFBoolean::new(true).as_ref(),
            ),
        ]);
        let taps = CFArray::from_retained_objects(&[sub_tap]);
        let uid = CFString::from_str(&NSUUID::new().UUIDString().to_string());
        let name = CFString::from_str("LocalScribe meeting audio");
        let configuration = dictionary(&[
            (kAudioAggregateDeviceUIDKey, uid.as_ref()),
            (kAudioAggregateDeviceNameKey, name.as_ref()),
            (
                kAudioAggregateDeviceIsPrivateKey,
                CFBoolean::new(true).as_ref(),
            ),
            (
                kAudioAggregateDeviceTapAutoStartKey,
                CFBoolean::new(true).as_ref(),
            ),
            (kAudioAggregateDeviceTapListKey, taps.as_ref()),
        ]);
        // SAFETY: The configuration uses documented aggregate device keys and value types.
        check(
            unsafe {
                AudioHardwareCreateAggregateDevice(
                    configuration.as_opaque(),
                    NonNull::from(&mut capture.aggregate),
                )
            },
            "Could not open the meeting audio device",
        )?;
        wait_until_alive(capture.aggregate)?;
        // SAFETY: kAudioTapPropertyFormat is an AudioStreamBasicDescription.
        let format: AudioStreamBasicDescription =
            unsafe { property(capture.tap, kAudioTapPropertyFormat, None)? };
        let rate = format.mSampleRate;
        if format.mFormatID != kAudioFormatLinearPCM
            || format.mFormatFlags & kAudioFormatFlagIsFloat == 0
            || format.mChannelsPerFrame != 1
            || format.mBytesPerFrame as usize != size_of::<f32>()
            || !(8_000.0..=384_000.0).contains(&rate)
        {
            return Err(error("Unsupported Core Audio tap format."));
        }
        capture.start_io(rate.round() as u32, epoch, sender)?;
        Ok(capture)
    }

    fn start_io(
        &mut self,
        rate: u32,
        epoch: Instant,
        sender: SyncSender<CaptureEvent>,
    ) -> io::Result<()> {
        let dropped = AtomicBool::new(false);
        let block = RcBlock::new(
            move |_: NonNull<AudioTimeStamp>,
                  input: NonNull<AudioBufferList>,
                  _: NonNull<AudioTimeStamp>,
                  _: NonNull<AudioBufferList>,
                  _: NonNull<AudioTimeStamp>| {
                // SAFETY: Core Audio owns the buffer for the duration of this callback, and
                // the negotiated format is mono Float32.
                let Some(samples) = (unsafe { input_samples(input, rate) }) else {
                    return;
                };
                let source = AudioSource::System;
                if dropped.load(Ordering::Relaxed) {
                    match sender.try_send(CaptureEvent::Fault {
                        source,
                        message:
                            "Meeting audio frames were lost because the recording queue was full."
                                .into(),
                    }) {
                        Ok(()) => dropped.store(false, Ordering::Relaxed),
                        Err(_) => return,
                    }
                }
                let span = Duration::from_secs_f64(samples.len() as f64 / f64::from(rate));
                let packet = CapturePacket {
                    source,
                    elapsed: epoch.elapsed().saturating_sub(span),
                    sample_rate: rate,
                    samples: samples.to_vec(),
                };
                if let Err(TrySendError::Full(_)) = sender.try_send(CaptureEvent::Packet(packet)) {
                    dropped.store(true, Ordering::Relaxed);
                }
            },
        );
        // SAFETY: Core Audio copies the block, whose captured state can be accessed by its
        // I/O thread. The I/O procedure is destroyed before the aggregate device.
        unsafe {
            check(
                AudioDeviceCreateIOProcIDWithBlock(
                    NonNull::from(&mut self.io_proc),
                    self.aggregate,
                    None,
                    RcBlock::as_ptr(&block),
                ),
                "Could not prepare the meeting audio stream",
            )?;
            check(
                AudioDeviceStart(self.aggregate, self.io_proc),
                "Could not start meeting audio. Check the system audio recording permission",
            )?;
        }
        self.started = true;
        Ok(())
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: These IDs belong to this capture. Stop and unregister the callback before
        // releasing the aggregate device, then destroy its underlying process tap.
        unsafe {
            if self.started {
                AudioDeviceStop(self.aggregate, self.io_proc);
            }
            if self.io_proc.is_some() {
                AudioDeviceDestroyIOProcID(self.aggregate, self.io_proc);
            }
            if self.aggregate != 0 {
                AudioHardwareDestroyAggregateDevice(self.aggregate);
            }
            if self.tap != 0 {
                AudioHardwareDestroyProcessTap(self.tap);
            }
        }
    }
}

// Keep the samples borrowed only for the lifetime of the callback that supplied `input`.
unsafe fn input_samples<'a>(input: NonNull<AudioBufferList>, rate: u32) -> Option<&'a [f32]> {
    // SAFETY: Read the buffer list header before touching the variable-length array.
    unsafe {
        if ptr::addr_of!((*input.as_ptr()).mNumberBuffers).read() != 1 {
            return None;
        }
        let buffer = ptr::addr_of!((*input.as_ptr()).mBuffers)
            .cast::<AudioBuffer>()
            .read();
        let bits = buffer.mData.cast::<f32>();
        let bytes = buffer.mDataByteSize as usize;
        if bits.is_null()
            || !bits.is_aligned()
            || buffer.mNumberChannels != 1
            || bytes == 0
            || !bytes.is_multiple_of(size_of::<f32>())
            || bytes / size_of::<f32>() > rate as usize * 5
        {
            return None;
        }
        Some(slice::from_raw_parts(bits, bytes / size_of::<f32>()))
    }
}

fn dictionary(entries: &[(&CStr, &CFType)]) -> CFRetained<CFDictionary<CFString, CFType>> {
    let keys: Vec<_> = entries
        .iter()
        .map(|(key, _)| CFString::from_str(key.to_str().expect("Core Audio dictionary key")))
        .collect();
    let keys: Vec<_> = keys.iter().map(|key| &**key).collect();
    let values: Vec<_> = entries.iter().map(|(_, value)| *value).collect();
    CFDictionary::from_slices(&keys, &values)
}

pub(super) fn process_object(pid: u32) -> io::Result<AudioObjectID> {
    let pid = i32::try_from(pid).map_err(error)?;
    // SAFETY: This selector takes a pid_t and returns an AudioObjectID.
    let id: AudioObjectID = unsafe {
        property(
            kAudioObjectSystemObject as AudioObjectID,
            kAudioHardwarePropertyTranslatePIDToProcessObject,
            Some(pid),
        )?
    };
    if id == 0 {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "The selected app has no audio stream. Join the meeting and try again.",
        ))
    } else {
        Ok(id)
    }
}

fn wait_until_alive(device: AudioObjectID) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        // SAFETY: kAudioDevicePropertyDeviceIsAlive is a UInt32.
        if matches!(
            unsafe { property::<u32>(device, kAudioDevicePropertyDeviceIsAlive, None) },
            Ok(1)
        ) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "The meeting audio device did not become ready.",
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

// T and the optional qualifier must match the property contract.
unsafe fn property<T>(
    id: AudioObjectID,
    selector: AudioObjectPropertySelector,
    pid: Option<i32>,
) -> io::Result<T> {
    let mut address = AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut storage = MaybeUninit::<T>::uninit();
    let mut bytes = size_of::<T>() as u32;
    let (qualifier_bytes, qualifier) = pid.as_ref().map_or((0, ptr::null()), |pid| {
        (size_of::<i32>() as u32, ptr::from_ref(pid).cast())
    });
    // SAFETY: Each argument points to storage of the documented size for the duration of the call.
    let status = unsafe {
        AudioObjectGetPropertyData(
            id,
            NonNull::from(&mut address),
            qualifier_bytes,
            qualifier,
            NonNull::from(&mut bytes),
            NonNull::from(&mut storage).cast(),
        )
    };
    check(status, "Could not read the meeting audio device")?;
    if bytes as usize != size_of::<T>() {
        return Err(error("Unexpected Core Audio property size."));
    }
    // SAFETY: On success, the property filled the complete value.
    Ok(unsafe { storage.assume_init() })
}

fn check(status: i32, context: &str) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(error(format!("{context} (Core Audio status {status}).")))
    }
}
