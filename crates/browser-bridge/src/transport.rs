//! Per-user local IPC. Unix uses a private socket directory; Windows uses a named
//! pipe whose ACL grants access only to the current logon SID.

#[cfg(unix)]
mod platform {
    use std::{
        fs, io,
        os::unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
        path::PathBuf,
        thread,
        time::Duration,
    };

    const FRAME_IO_TIMEOUT: Duration = Duration::from_secs(1);

    fn path() -> io::Result<PathBuf> {
        Ok(crate::desktop_ipc::private_directory()?.join("bridge.sock"))
    }

    fn verify_socket(metadata: &fs::Metadata) -> io::Result<()> {
        if !metadata.file_type().is_socket()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Media socket must be private to this user",
            ));
        }
        Ok(())
    }

    pub struct Listener(UnixListener);
    impl Listener {
        pub fn accept(&self) -> io::Result<UnixStream> {
            let (stream, _) = self.0.accept()?;
            // macOS inherits the listener's nonblocking mode. The client can
            // connect before its frame arrives, so wait for it with a timeout.
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(FRAME_IO_TIMEOUT))?;
            stream.set_write_timeout(Some(FRAME_IO_TIMEOUT))?;
            Ok(stream)
        }
    }

    pub fn bind() -> io::Result<Listener> {
        let socket = path()?;
        match fs::symlink_metadata(&socket) {
            Ok(metadata) => {
                if !metadata.file_type().is_socket() || metadata.uid() != unsafe { libc::geteuid() }
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "The existing media endpoint is not a socket owned by this user.",
                    ));
                }
                fs::remove_file(&socket)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Listener(listener))
    }

    pub fn connect() -> io::Result<UnixStream> {
        let socket = path()?;
        verify_socket(&fs::symlink_metadata(&socket)?)?;
        UnixStream::connect(socket)
    }
    pub fn wake_listener() {
        if let Ok(mut stream) = connect() {
            use std::io::Write;
            let _ = stream.write_all(&[0, 0, 0, 0]);
        }
        thread::sleep(Duration::from_millis(5));
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{io::Write, sync::mpsc};

        #[test]
        fn accepted_stream_waits_for_a_split_frame_on_a_nonblocking_listener() {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("bridge.sock");
            let listener = UnixListener::bind(&path).unwrap();
            listener.set_nonblocking(true).unwrap();
            let mut client = UnixStream::connect(&path).unwrap();
            let (accepted, ready) = mpsc::channel();
            let reader = thread::spawn(move || {
                let mut stream = Listener(listener).accept().unwrap();
                assert_eq!(stream.read_timeout().unwrap(), Some(FRAME_IO_TIMEOUT));
                accepted.send(()).unwrap();
                assert_eq!(
                    crate::read_frame(&mut stream).unwrap(),
                    Some(b"audio".to_vec())
                );
            });
            ready.recv().unwrap();
            thread::sleep(Duration::from_millis(40));
            client.write_all(&5_u32.to_le_bytes()).unwrap();
            thread::sleep(Duration::from_millis(40));
            client.write_all(b"audio").unwrap();
            reader.join().unwrap();
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::{
        ffi::OsStr,
        fs::File,
        io,
        os::windows::{
            ffi::OsStrExt,
            io::{FromRawHandle, OwnedHandle, RawHandle},
        },
        ptr::{null, null_mut},
        time::{Duration, Instant},
    };
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
        },
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
        },
        System::{
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
            },
            Threading::{CreateMutexW, GetCurrentProcess, OpenProcessToken},
        },
    };

    const PIPE_NAME: &str = r"\\.\pipe\Sonafolio.Preview.Browser";
    const GENERIC_READ_WRITE: u32 = 0xC0000000;

    fn sid_string() -> io::Result<String> {
        unsafe {
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut needed = 0;
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
            let mut buffer = vec![0u8; needed as usize];
            if GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            ) == 0
            {
                CloseHandle(token);
                return Err(io::Error::last_os_error());
            }
            let user = buffer.as_ptr().cast::<TOKEN_USER>().read_unaligned();
            // Convert the SID to its canonical SDDL form through a one-entry ACL.
            let mut sid_text = null_mut();
            use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
            if ConvertSidToStringSidW(user.User.Sid, &mut sid_text) == 0 {
                CloseHandle(token);
                return Err(io::Error::last_os_error());
            }
            let mut len = 0;
            while *sid_text.add(len) != 0 {
                len += 1;
            }
            let value = String::from_utf16_lossy(std::slice::from_raw_parts(sid_text, len));
            windows_sys::Win32::Foundation::LocalFree(sid_text.cast());
            CloseHandle(token);
            Ok(value)
        }
    }

    fn pipe_name() -> io::Result<String> {
        Ok(format!("{PIPE_NAME}.{}", sid_string()?))
    }

    pub fn private_endpoint(name: &str) -> io::Result<String> {
        if name.is_empty()
            || name.len() > 80
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(format!(
            r"\\.\pipe\Sonafolio.Preview.{name}.{}",
            sid_string()?
        ))
    }

    fn attributes() -> io::Result<(Vec<u16>, SECURITY_ATTRIBUTES, *mut core::ffi::c_void)> {
        let sddl: Vec<u16> = OsStr::new(&format!("D:P(A;;GA;;;{})", sid_string()?))
            .encode_wide()
            .chain(Some(0))
            .collect();
        unsafe {
            let mut descriptor = null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let attrs = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            Ok((sddl, attrs, descriptor))
        }
    }

    pub struct Listener {
        name: Vec<u16>,
        _reservation: OwnedHandle,
    }
    impl Listener {
        pub fn accept(&self) -> io::Result<File> {
            let (_keep, attrs, descriptor) = attributes()?;
            let handle = unsafe {
                CreateNamedPipeW(
                    self.name.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    255,
                    8192,
                    8192,
                    0,
                    &attrs,
                )
            };
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(descriptor);
            }
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let connected = unsafe { ConnectNamedPipe(handle, null_mut()) } != 0
                || unsafe { GetLastError() } == 535;
            if !connected {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(io::Error::last_os_error());
            }
            Ok(unsafe { File::from_raw_handle(handle as RawHandle) })
        }
    }
    pub fn bind() -> io::Result<Listener> {
        bind_named(&pipe_name()?)
    }
    pub fn bind_named(name: &str) -> io::Result<Listener> {
        let suffix = name
            .strip_prefix(r"\\.\pipe\")
            .ok_or(io::ErrorKind::InvalidInput)?;
        let reservation = format!("Global\\{suffix}");
        let reservation: Vec<_> = OsStr::new(&reservation)
            .encode_wide()
            .chain(Some(0))
            .collect();
        let (_keep, attrs, descriptor) = attributes()?;
        // A reservation survives the gap between consecutive named-pipe connections.
        // Its ACL matches the pipe so two preview instances cannot receive each other's messages.
        let (handle, error) = unsafe {
            let handle = CreateMutexW(&attrs, 0, reservation.as_ptr());
            let error = GetLastError();
            windows_sys::Win32::Foundation::LocalFree(descriptor);
            (handle, error)
        };
        if handle.is_null() {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let reservation = unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) };
        if error == ERROR_ALREADY_EXISTS {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "The local app channel is already in use.",
            ));
        }
        Ok(Listener {
            name: OsStr::new(name).encode_wide().chain(Some(0)).collect(),
            _reservation: reservation,
        })
    }
    pub fn connect() -> io::Result<File> {
        connect_named(&pipe_name()?)
    }
    pub fn connect_named(name: &str) -> io::Result<File> {
        let name: Vec<u16> = OsStr::new(name).encode_wide().chain(Some(0)).collect();
        let start = Instant::now();
        loop {
            let handle = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                return Ok(unsafe { File::from_raw_handle(handle as RawHandle) });
            }
            if start.elapsed() > Duration::from_secs(3) {
                return Err(io::Error::last_os_error());
            }
            if unsafe { WaitNamedPipeW(name.as_ptr(), 100) } == 0 {
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }
    pub fn cancel_listener(thread_handle: HANDLE) {
        use windows_sys::Win32::System::IO::CancelSynchronousIo;
        use windows_sys::Win32::System::Threading::{GetThreadId, OpenThread, THREAD_TERMINATE};
        let id = unsafe { GetThreadId(thread_handle) };
        if id == 0 {
            return;
        }
        let target = unsafe { OpenThread(THREAD_TERMINATE, 0, id) };
        if target.is_null() {
            return;
        }
        unsafe {
            let _ = CancelSynchronousIo(target);
            CloseHandle(target);
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use std::io;
    pub struct Listener;
    impl Listener {
        pub fn accept(&self) -> io::Result<std::fs::File> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
    pub fn bind() -> io::Result<Listener> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

pub use platform::bind;
#[cfg(windows)]
pub use platform::cancel_listener;
#[cfg(any(unix, windows))]
pub use platform::connect;
#[cfg(unix)]
pub use platform::wake_listener;
#[cfg(windows)]
pub use platform::{bind_named, connect_named, private_endpoint};
