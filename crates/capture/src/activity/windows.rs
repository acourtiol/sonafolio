use std::{collections::BTreeSet, ffi::OsString, io, os::windows::ffi::OsStringExt, path::PathBuf};

use wasapi::{DeviceEnumerator, Direction, SessionState, WasapiError};
use windows::{
    Win32::{
        Foundation::{CloseHandle, STILL_ACTIVE},
        System::{
            Com::CoUninitialize,
            Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
    },
    core::PWSTR,
};

use super::{AudioActivity, Flow};

/// Read active sessions on every active endpoint without opening a stream.
/// The returned values contain no COM interfaces and are safe for the polling/UI layer to keep.
pub(super) fn scan(flow: Flow) -> io::Result<Vec<AudioActivity>> {
    let _apartment = ComApartment::initialize()?;
    scan_initialized(match flow {
        Flow::Input => Direction::Capture,
        Flow::Output => Direction::Render,
    })
}

fn scan_initialized(direction: Direction) -> io::Result<Vec<AudioActivity>> {
    let enumerator = DeviceEnumerator::new().map_err(wasapi_error)?;
    let devices = enumerator
        .get_device_collection(direction)
        .map_err(wasapi_error)?;
    let device_count = devices.get_nbr_devices().map_err(wasapi_error)?;
    let mut pids = BTreeSet::new();

    for device_index in 0..device_count {
        let device = match devices.get_device_at_index(device_index) {
            Ok(device) => device,
            Err(error) if is_endpoint_race(&error) => continue,
            Err(error) => return Err(wasapi_error(error)),
        };
        let manager = match device.get_iaudiosessionmanager() {
            Ok(manager) => manager,
            Err(error) if is_endpoint_race(&error) => continue,
            Err(error) => return Err(wasapi_error(error)),
        };
        let sessions = match manager.get_audiosessionenumerator() {
            Ok(sessions) => sessions,
            Err(error) if is_endpoint_race(&error) => continue,
            Err(error) => return Err(wasapi_error(error)),
        };
        let session_count = match sessions.get_count() {
            Ok(count) => count,
            Err(error) if is_endpoint_race(&error) => continue,
            Err(error) => return Err(wasapi_error(error)),
        };

        for session_index in 0..session_count {
            let session = match sessions.get_session(session_index) {
                Ok(session) => session,
                Err(error) if is_endpoint_race(&error) => continue,
                Err(error) => return Err(wasapi_error(error)),
            };
            let state = match session.get_state() {
                Ok(state) => state,
                Err(error) if is_endpoint_race(&error) => continue,
                Err(error) => return Err(wasapi_error(error)),
            };
            if state != SessionState::Active {
                continue;
            }
            let pid = match session.get_process_id() {
                Ok(pid) => pid,
                Err(error) if is_endpoint_race(&error) => continue,
                Err(error) => return Err(wasapi_error(error)),
            };
            if pid != 0 {
                pids.insert(pid);
            }
        }
    }

    let mut active = Vec::with_capacity(pids.len());
    for pid in pids {
        let app_ids = match process_image_id(pid)? {
            ProcessImage::Named(app_id) => vec![app_id],
            ProcessImage::AccessDenied => Vec::new(),
            ProcessImage::Exited => continue,
        };
        active.push(AudioActivity { pid, app_ids });
    }
    Ok(active)
}

struct ComApartment;

pub(super) fn process_identity_matches(pid: u32, expected: &str) -> io::Result<bool> {
    Ok(
        matches!(process_image_id(pid)?, ProcessImage::Named(id) if id.eq_ignore_ascii_case(expected)),
    )
}

impl ComApartment {
    fn initialize() -> io::Result<Self> {
        wasapi::initialize_mta().ok().map_err(|error| {
            io::Error::other(format!(
                "Initializing COM for the audio-session scan: {error}"
            ))
        })?;
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // All WASAPI wrappers are scoped to scan_initialized and have released
        // their COM references before this per-call MTA initialization ends.
        unsafe { CoUninitialize() };
    }
}

enum ProcessImage {
    Named(String),
    AccessDenied,
    Exited,
}

fn process_image_id(pid: u32) -> io::Result<ProcessImage> {
    let process = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(process) => process,
        Err(error) if is_access_denied(error.code().0 as u32) => {
            return Ok(ProcessImage::AccessDenied);
        }
        Err(error) if is_process_exit_race(error.code().0 as u32) => {
            return Ok(ProcessImage::Exited);
        }
        Err(error) => {
            return Err(io::Error::other(format!(
                "Opening process {pid} while resolving audio-session activity: {error}"
            )));
        }
    };

    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    let query = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    };
    // Audio sessions can outlive their process. An exited process can still
    // have a valid handle, and an image-name query then reports a generic error.
    let exited = if query.is_err() {
        let mut exit_code = 0;
        unsafe { GetExitCodeProcess(process, &mut exit_code) }.is_ok()
            && exit_code != STILL_ACTIVE.0 as u32
    } else {
        false
    };
    let _ = unsafe { CloseHandle(process) };
    match query {
        Ok(()) => {}
        Err(error) if exited || is_process_exit_race(error.code().0 as u32) => {
            return Ok(ProcessImage::Exited);
        }
        Err(error) if is_access_denied(error.code().0 as u32) => {
            return Ok(ProcessImage::AccessDenied);
        }
        Err(error) => {
            return Err(io::Error::other(format!(
                "Resolving image for audio process {pid}: {error}"
            )));
        }
    }

    buffer.truncate(length as usize);
    let path = PathBuf::from(OsString::from_wide(&buffer));
    let Some(stem) = path.file_stem() else {
        return Ok(ProcessImage::Exited);
    };
    let stem = stem.to_string_lossy();
    if stem.is_empty() {
        return Ok(ProcessImage::Exited);
    }
    // Match .NET Process.ProcessName: executable basename, without `.exe`.
    Ok(ProcessImage::Named(stem.to_ascii_lowercase()))
}

fn wasapi_error(error: WasapiError) -> io::Error {
    io::Error::other(format!("WASAPI audio-session scan failed: {error}"))
}

fn is_endpoint_race(error: &WasapiError) -> bool {
    matches!(error, WasapiError::Windows(error) if is_endpoint_race_hresult(error.code().0 as u32))
}

fn is_endpoint_race_hresult(code: u32) -> bool {
    matches!(
        code,
        0x8889_0004 // AUDCLNT_E_DEVICE_INVALIDATED
            | 0x8889_0026 // AUDCLNT_E_RESOURCES_INVALIDATED
            | 0x8001_0108 // RPC_E_DISCONNECTED
            | 0x8004_01FD // CO_E_OBJNOTCONNECTED
            | 0x8007_048F // HRESULT_FROM_WIN32(ERROR_DEVICE_NOT_CONNECTED)
            | 0x8007_0490 // HRESULT_FROM_WIN32(ERROR_NOT_FOUND)
    )
}

fn is_access_denied(code: u32) -> bool {
    code == 0x8007_0005 // HRESULT_FROM_WIN32(ERROR_ACCESS_DENIED)
}

fn is_process_exit_race(code: u32) -> bool {
    matches!(
        code,
        0x8007_0057 // HRESULT_FROM_WIN32(ERROR_INVALID_PARAMETER), PID exited
            | 0x8007_0490 // HRESULT_FROM_WIN32(ERROR_NOT_FOUND)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_race_classification_is_narrow() {
        assert!(is_endpoint_race_hresult(0x8889_0004));
        assert!(is_endpoint_race_hresult(0x8001_0108));
        assert!(!is_endpoint_race_hresult(0x8007_0005));
        assert!(!is_endpoint_race_hresult(0x8000_4005));
    }

    #[test]
    fn process_race_classification_is_narrow() {
        assert!(is_access_denied(0x8007_0005));
        assert!(!is_process_exit_race(0x8007_0005));
        assert!(is_process_exit_race(0x8007_0057));
        assert!(!is_process_exit_race(0x8000_4005));
    }

    #[test]
    fn app_id_uses_process_name_without_extension() {
        assert_eq!(
            PathBuf::from(r"C:\Program Files\Zoom\Zoom.exe")
                .file_stem()
                .and_then(|name| name.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("zoom")
        );
    }

    #[test]
    #[ignore = "read-only native WASAPI metadata smoke; does not open or sample a microphone"]
    fn native_capture_session_scan_materializes_unique_processes() {
        assert_unique_processes(scan(Flow::Input).unwrap());
    }

    #[test]
    #[ignore = "read-only native WASAPI metadata smoke; does not open or sample playback"]
    fn native_playback_session_scan_materializes_unique_processes() {
        let activity = scan(Flow::Output).unwrap();
        if let Ok(pid) = std::env::var("LOCALSCRIBE_TEST_PLAYBACK_PID") {
            let pid = pid.parse::<u32>().unwrap();
            let session = activity
                .iter()
                .find(|session| session.pid == pid)
                .unwrap_or_else(|| panic!("Playback PID {pid} was not active: {activity:?}"));
            assert!(!session.app_ids.is_empty());
            assert!(process_identity_matches(pid, &session.app_ids[0]).unwrap());
            assert!(!process_identity_matches(pid, "not-the-test-process").unwrap());
            assert!(
                !scan(Flow::Input)
                    .unwrap()
                    .iter()
                    .any(|session| session.pid == pid)
            );
        }
        assert_unique_processes(activity);
    }

    fn assert_unique_processes(activity: Vec<AudioActivity>) {
        let mut previous_pid = 0;
        for item in activity {
            assert_ne!(item.pid, 0);
            assert!(item.pid > previous_pid);
            assert!(item.app_ids.iter().all(|id| !id.is_empty()));
            previous_pid = item.pid;
        }
    }
}
