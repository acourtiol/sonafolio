use super::profile_name;
use std::{io, os::windows::ffi::OsStrExt, path::Path, ptr};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS},
        System::Registry::{
            HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
        },
        UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify},
    },
    core::PCWSTR,
};

const SCHEMES: [&str; 2] = ["localscribe-preview", "localscribe"];
const OWNER_VALUE: &str = "LocalScribePreviewCommand";
const PROFILE_VALUE: &str = "LocalScribePreviewProfile";

pub(super) fn register() -> io::Result<()> {
    let command = launch_command(&std::env::current_exe()?)?;
    let profile = registry_string(&profile_name().ok_or(io::ErrorKind::NotFound)?);
    for scheme in SCHEMES {
        register_scheme(&format!(r"Software\Classes\{scheme}"), &command, &profile)?;
    }
    notify_shell();
    Ok(())
}

fn register_scheme(key: &str, command: &[u16], profile: &[u16]) -> io::Result<()> {
    let label = registry_string("URL:LocalScribe recording shortcut");
    set_value(key, ptr::null(), &label)?;
    set_value(&format!(r"{key}\shell\open\command"), ptr::null(), command)?;
    set_value(key, registry_string("URL Protocol").as_ptr(), &[0])?;
    set_value(key, registry_string(OWNER_VALUE).as_ptr(), command)?;
    set_value(key, registry_string(PROFILE_VALUE).as_ptr(), profile)
}

/// A moved or updated preview may renew only the associations it previously registered.
pub(crate) fn refresh_registration(profile: &str) {
    let Ok(command) = std::env::current_exe().and_then(|path| launch_command(&path)) else {
        return;
    };
    let profile = registry_string(profile);
    let mut changed = false;
    for scheme in SCHEMES {
        changed |= refresh_owned_scheme(&format!(r"Software\Classes\{scheme}"), &command, &profile)
            .unwrap_or(false);
    }
    if changed {
        notify_shell();
    }
}

fn refresh_owned_scheme(key: &str, command: &[u16], profile: &[u16]) -> io::Result<bool> {
    if read_value(key, registry_string(PROFILE_VALUE).as_ptr())?.as_deref() != Some(profile) {
        return Ok(false);
    }
    let owner = registry_string(OWNER_VALUE);
    let command_key = format!(r"{key}\shell\open\command");
    let Some(previous) = read_value(key, owner.as_ptr())? else {
        return Ok(false);
    };
    if previous == command || read_value(&command_key, ptr::null())?.as_deref() != Some(&previous) {
        return Ok(false);
    }
    set_value(&command_key, ptr::null(), command)?;
    set_value(key, owner.as_ptr(), command)?;
    Ok(true)
}

fn notify_shell() {
    // Let the Windows shell refresh its cached associations after the per-user update.
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            ptr::null(),
            ptr::null(),
        )
    };
}

fn launch_command(executable: &Path) -> io::Result<Vec<u16>> {
    if !executable.is_absolute()
        || executable
            .as_os_str()
            .encode_wide()
            .any(|unit| matches!(unit, 0 | 34 | 37))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok("\""
        .encode_utf16()
        .chain(executable.as_os_str().encode_wide())
        .chain("\" \"%1\"".encode_utf16())
        .chain([0])
        .collect())
}

fn registry_string(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn read_value(key: &str, name: PCWSTR) -> io::Result<Option<Vec<u16>>> {
    let key = registry_string(key);
    let mut data = vec![0u16; 4096];
    let mut size = std::mem::size_of_val(data.as_slice()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name,
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            data.as_mut_ptr().cast(),
            &mut size,
        )
    };
    match status {
        ERROR_SUCCESS => {
            data.truncate(size as usize / std::mem::size_of::<u16>());
            Ok(Some(data))
        }
        ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA => Ok(None),
        status => Err(io::Error::from_raw_os_error(status as i32)),
    }
}

fn set_value(key: &str, name: PCWSTR, value: &[u16]) -> io::Result<()> {
    let key = registry_string(key);
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name,
            REG_SZ,
            value.as_ptr().cast(),
            std::mem::size_of_val(value) as u32,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_the_program_and_uri_placeholder_separately() {
        let exe = Path::new(r"C:\LocalScribe Preview\localscribe-desktop.exe");
        let command = launch_command(exe).unwrap();
        assert_eq!(
            String::from_utf16(&command[..command.len() - 1]).unwrap(),
            r#""C:\LocalScribe Preview\localscribe-desktop.exe" "%1""#
        );
        assert!(launch_command(Path::new(r"C:\Preview%1\localscribe-desktop.exe")).is_err());
    }

    #[test]
    fn refresh_updates_owned_association_and_leaves_a_replacement_in_place() {
        struct TestKey(Vec<u16>);
        impl Drop for TestKey {
            fn drop(&mut self) {
                use windows_sys::Win32::System::Registry::RegDeleteTreeW;
                unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, self.0.as_ptr()) };
            }
        }
        let key = format!(
            r"Software\Classes\LocalScribeRecordingTest-{}",
            uuid::Uuid::new_v4()
        );
        let _cleanup = TestKey(registry_string(&key));
        let first = launch_command(Path::new(r"C:\Preview 1\localscribe-desktop.exe")).unwrap();
        let next = launch_command(Path::new(r"C:\Preview 2\localscribe-desktop.exe")).unwrap();
        let foreign = launch_command(Path::new(r"C:\Legacy\LocalScribe.App.exe")).unwrap();
        let profile = registry_string("test-profile");
        assert!(!refresh_owned_scheme(&key, &first, &profile).unwrap());
        register_scheme(&key, &first, &profile).unwrap();
        assert_eq!(
            read_value(&key, registry_string("URL Protocol").as_ptr()).unwrap(),
            Some(vec![0])
        );
        assert!(!refresh_owned_scheme(&key, &next, &registry_string("another-profile")).unwrap());
        assert!(refresh_owned_scheme(&key, &next, &profile).unwrap());
        let command_key = format!(r"{key}\shell\open\command");
        assert_eq!(read_value(&command_key, ptr::null()).unwrap(), Some(next));
        set_value(&command_key, ptr::null(), &foreign).unwrap();
        assert!(!refresh_owned_scheme(&key, &first, &profile).unwrap());
        assert_eq!(
            read_value(&command_key, ptr::null()).unwrap(),
            Some(foreign)
        );
    }
}
