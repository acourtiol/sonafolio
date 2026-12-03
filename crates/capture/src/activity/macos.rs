//! Read-only audio activity metadata from the Core Audio process objects.
//!
//! This queries process state only. It never opens a device, reads samples, or requests
//! Accessibility permission.

use objc2_core_audio::*;
use objc2_core_foundation::{CFRetained, CFString};
use std::{
    fmt, io,
    mem::{MaybeUninit, size_of},
    ptr::{self, NonNull},
};

use super::{AudioActivity, Flow};

const MAX_PROCESS_OBJECTS: usize = 16_384;

pub(super) fn process_identity_matches(pid: u32, expected: &str) -> io::Result<bool> {
    let object = match crate::tap::process_object(pid) {
        Ok(object) => object,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match read_bundle_id(object) {
        Ok(id) => Ok(id.is_some_and(|id| id.eq_ignore_ascii_case(expected))),
        Err(error) if is_disappeared_object(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn scan(flow: Flow) -> io::Result<Vec<AudioActivity>> {
    let running_selector = match flow {
        Flow::Input => kAudioProcessPropertyIsRunningInput,
        Flow::Output => kAudioProcessPropertyIsRunningOutput,
    };
    let process_ids = process_object_ids()?;
    let mut activities = Vec::new();
    for process_id in process_ids {
        if process_id == kAudioObjectUnknown as AudioObjectID {
            continue;
        }
        let is_running = match read_property::<u32>(process_id, running_selector) {
            Ok(value) => value != 0,
            Err(error) if is_disappeared_object(&error) => continue,
            Err(error) => return Err(error),
        };
        if !is_running {
            continue;
        }

        // PID and bundle ID are fetched after the activity flag because Core Audio process
        // objects can disappear at any point during a meeting app's helper-process churn.
        let pid = match read_property::<i32>(process_id, kAudioProcessPropertyPID) {
            Ok(pid) if pid > 0 => pid as u32,
            Ok(_) => continue,
            Err(error) if is_disappeared_object(&error) => continue,
            Err(error) => return Err(error),
        };
        let bundle_id = match read_bundle_id(process_id) {
            Ok(bundle_id) => bundle_id,
            Err(error) if is_disappeared_object(&error) => continue,
            Err(error) => return Err(error),
        };
        activities.push(AudioActivity {
            pid,
            app_ids: bundle_id.into_iter().collect(),
        });
    }
    activities.sort_unstable_by_key(|activity| activity.pid);
    let mut merged: Vec<AudioActivity> = Vec::with_capacity(activities.len());
    for mut activity in activities {
        if let Some(previous) = merged
            .last_mut()
            .filter(|previous| previous.pid == activity.pid)
        {
            for app_id in activity.app_ids.drain(..) {
                if !previous.app_ids.contains(&app_id) {
                    previous.app_ids.push(app_id);
                }
            }
        } else {
            merged.push(activity);
        }
    }
    for activity in &mut merged {
        activity.app_ids.sort();
    }
    Ok(merged)
}

fn process_object_ids() -> io::Result<Vec<AudioObjectID>> {
    let mut address = address(kAudioHardwarePropertyProcessObjectList);
    // The global process list is a variable-length array of AudioObjectIDs. A bounded retry
    // handles the normal race where a helper starts or exits between size and data queries.
    for _ in 0..3 {
        let mut byte_count = 0u32;
        // SAFETY: The address and size output are valid for this property query.
        let status = unsafe {
            AudioObjectGetPropertyDataSize(
                kAudioObjectSystemObject as AudioObjectID,
                NonNull::from(&mut address),
                0,
                ptr::null(),
                NonNull::from(&mut byte_count),
            )
        };
        check(status, "Could not enumerate Core Audio processes")?;
        let bytes = byte_count as usize;
        if !bytes.is_multiple_of(size_of::<AudioObjectID>()) {
            return Err(invalid_data(
                "Core Audio returned a malformed process list.",
            ));
        }
        let count = bytes / size_of::<AudioObjectID>();
        if count > MAX_PROCESS_OBJECTS {
            return Err(invalid_data(
                "Core Audio returned too many process objects.",
            ));
        }
        if count == 0 {
            return Ok(Vec::new());
        }

        let mut objects = vec![kAudioObjectUnknown as AudioObjectID; count];
        let mut actual_bytes = byte_count;
        // SAFETY: `objects` is initialized and has exactly the size requested above. Core Audio
        // writes only the returned property data and updates `actual_bytes` with its byte count.
        let status = unsafe {
            AudioObjectGetPropertyData(
                kAudioObjectSystemObject as AudioObjectID,
                NonNull::from(&mut address),
                0,
                ptr::null(),
                NonNull::from(&mut actual_bytes),
                NonNull::new(objects.as_mut_ptr().cast()).expect("nonempty process list"),
            )
        };
        if status == kAudioHardwareBadPropertySizeError {
            continue;
        }
        check(status, "Could not read Core Audio process list")?;
        let actual = actual_bytes as usize;
        if actual > bytes || !actual.is_multiple_of(size_of::<AudioObjectID>()) {
            continue;
        }
        objects.truncate(actual / size_of::<AudioObjectID>());
        return Ok(objects);
    }
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        "The Core Audio process list kept changing during audio activity detection.",
    ))
}

fn read_property<T: Copy>(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
) -> io::Result<T> {
    let mut address = address(selector);
    let mut storage = MaybeUninit::<T>::uninit();
    let mut byte_count = size_of::<T>() as u32;
    // SAFETY: The output buffer is sized to T and remains valid for the duration of the call.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&mut address),
            0,
            ptr::null(),
            NonNull::from(&mut byte_count),
            NonNull::from(&mut storage).cast(),
        )
    };
    check(
        status,
        "Could not read Core Audio microphone activity metadata",
    )?;
    if byte_count as usize != size_of::<T>() {
        return Err(invalid_data(
            "Core Audio returned unexpected microphone activity metadata size.",
        ));
    }
    // SAFETY: Core Audio succeeded and reported that it filled exactly size_of::<T>() bytes.
    Ok(unsafe { storage.assume_init() })
}

fn read_bundle_id(object: AudioObjectID) -> io::Result<Option<String>> {
    let mut address = address(kAudioProcessPropertyBundleID);
    let mut raw = MaybeUninit::<*mut CFString>::uninit();
    let mut byte_count = size_of::<*mut CFString>() as u32;
    // Core Audio returns an owned CFStringRef for this property. Transfer that +1 ownership into
    // CFRetained below; do not retain-and-leak a second reference.
    // SAFETY: The result points to storage for exactly one CFStringRef.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&mut address),
            0,
            ptr::null(),
            NonNull::from(&mut byte_count),
            NonNull::from(&mut raw).cast(),
        )
    };
    check(
        status,
        "Could not read Core Audio process bundle identifier",
    )?;
    if byte_count as usize != size_of::<*mut CFString>() {
        return Err(invalid_data(
            "Core Audio returned an unexpected bundle identifier size.",
        ));
    }
    // SAFETY: The property query succeeded and filled one CFStringRef slot.
    let raw = unsafe { raw.assume_init() };
    let Some(raw) = NonNull::new(raw) else {
        return Ok(None);
    };
    // SAFETY: Core Audio transfers ownership of the returned CFStringRef to the caller.
    let owned: CFRetained<CFString> = unsafe { CFRetained::from_raw(raw) };
    let value = owned.to_string();
    let value = value.trim();
    if value.is_empty() {
        Ok(None)
    } else {
        Ok(Some(value.to_owned()))
    }
}

fn address(selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn check(status: i32, context: &str) -> io::Result<()> {
    if status == kAudioHardwareNoError {
        Ok(())
    } else {
        Err(io::Error::other(CoreAudioError {
            context: context.to_owned(),
            status,
        }))
    }
}

fn is_disappeared_object(error: &io::Error) -> bool {
    error
        .get_ref()
        .and_then(|source| source.downcast_ref::<CoreAudioError>())
        .is_some_and(|error| is_disappeared_status(error.status))
}

#[derive(Debug)]
struct CoreAudioError {
    context: String,
    status: i32,
}

impl fmt::Display for CoreAudioError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} (Core Audio status {}).",
            self.context, self.status
        )
    }
}

impl std::error::Error for CoreAudioError {}

fn is_disappeared_status(status: i32) -> bool {
    status == kAudioHardwareBadObjectError
}

fn invalid_data(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bad_object_is_treated_as_a_process_race() {
        assert!(is_disappeared_status(kAudioHardwareBadObjectError));
        assert!(!is_disappeared_status(kAudioHardwareUnknownPropertyError));
        assert!(!is_disappeared_status(kAudioHardwareNoError));
        assert!(is_disappeared_object(
            &check(kAudioHardwareBadObjectError, "test").unwrap_err()
        ));
        assert!(!is_disappeared_object(
            &check(kAudioHardwareUnknownPropertyError, "test").unwrap_err()
        ));
    }
}
