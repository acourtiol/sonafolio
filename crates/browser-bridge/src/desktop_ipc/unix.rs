use super::{IO_CHUNK, MAX_REQUEST, POLL_INTERVAL, READ_TIMEOUT};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    ops::Range,
    os::fd::AsRawFd,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

pub struct Service {
    socket: PathBuf,
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    _lease: File,
}

impl Service {
    pub fn bind(name: &str, receive: impl Fn(&[u8]) -> bool + Send + 'static) -> io::Result<Self> {
        Self::listen(name, false, move |bytes| vec![u8::from(receive(bytes))])
    }

    pub fn bind_rpc(
        name: &str,
        receive: impl Fn(&[u8]) -> Vec<u8> + Send + 'static,
    ) -> io::Result<Self> {
        Self::listen(name, true, receive)
    }

    fn listen(
        name: &str,
        framed: bool,
        receive: impl Fn(&[u8]) -> Vec<u8> + Send + 'static,
    ) -> io::Result<Self> {
        let socket = endpoint(name)?;
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(socket.with_extension("lock"))?;
        if !lease.metadata()?.is_file() {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        match lease.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(io::ErrorKind::AddrInUse.into()),
            Err(TryLockError::Error(error)) => return Err(error),
        }
        match fs::symlink_metadata(&socket) {
            Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(&socket)?,
            Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(&socket)?;
        listener.set_nonblocking(true)?;
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopping);
        let worker = thread::Builder::new()
            .name("sonafolio-desktop-ipc".into())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let result = stream
                                .set_nonblocking(true)
                                .and_then(|_| receive_one(&mut stream, &stop, framed, &receive));
                            #[cfg(test)]
                            if let Err(error) = &result {
                                eprintln!("Desktop IPC server: {error}");
                            }
                            let _ = result;
                        }
                        Err(_) => thread::sleep(POLL_INTERVAL),
                    }
                }
            })?;
        Ok(Self {
            socket,
            stopping,
            worker: Some(worker),
            _lease: lease,
        })
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = fs::remove_file(&self.socket);
    }
}

pub fn send(name: &str, request: &[u8]) -> io::Result<()> {
    if request.is_empty() || request.len() > MAX_REQUEST {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut stream = connect(name)?;
    let deadline = Instant::now() + READ_TIMEOUT;
    write_bounded(
        &mut stream,
        &(request.len() as u16).to_le_bytes(),
        deadline,
        None,
    )?;
    write_bounded(&mut stream, request, deadline, None)?;
    let mut response = [0];
    read_bounded(
        &mut stream,
        &mut response,
        Instant::now() + READ_TIMEOUT,
        None,
    )?;
    if response == [1] {
        Ok(())
    } else {
        Err(io::ErrorKind::WouldBlock.into())
    }
}

fn connect(name: &str) -> io::Result<UnixStream> {
    let path = endpoint(name)?;
    let deadline = Instant::now() + READ_TIMEOUT;
    loop {
        match UnixStream::connect(&path) {
            Ok(stream) => {
                stream.set_nonblocking(true)?;
                return Ok(stream);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) && Instant::now() < deadline =>
            {
                thread::sleep(POLL_INTERVAL);
            }
            Err(error) => return Err(error),
        }
    }
}

pub fn exchange(name: &str, request: &[u8]) -> io::Result<Vec<u8>> {
    let mut stream = connect(name)?;
    write_packet(&mut stream, request, None)
        .map_err(|error| io::Error::new(error.kind(), format!("write request: {error}")))?;
    read_packet(&mut stream, None, true)
        .map_err(|error| io::Error::new(error.kind(), format!("read response: {error}")))
}

fn endpoint(name: &str) -> io::Result<PathBuf> {
    let user = unsafe { libc::geteuid() };
    // macOS also bounds Unix socket paths to a small fixed buffer.
    let directory = Path::new("/tmp").join(format!(".sonafolio-desktop-{user}"));
    match DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(&directory)?;
    if !metadata.is_dir() || metadata.uid() != user || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The desktop socket directory must be private to this user.",
        ));
    }
    let digest = hex::encode(Sha256::digest(name));
    Ok(directory.join(format!("{}.sock", &digest[..40])))
}

fn receive_one(
    stream: &mut UnixStream,
    stop: &AtomicBool,
    framed: bool,
    receive: &impl Fn(&[u8]) -> Vec<u8>,
) -> io::Result<()> {
    let request = read_packet(stream, Some(stop), framed)
        .map_err(|error| io::Error::new(error.kind(), format!("read request: {error}")))?;
    let reply = receive(&request);
    if framed {
        write_packet(stream, &reply, Some(stop))
    } else {
        write_bounded(stream, &reply, Instant::now() + READ_TIMEOUT, Some(stop))
    }
    .map_err(|error| io::Error::new(error.kind(), format!("write response: {error}")))
}

fn write_packet(
    stream: &mut UnixStream,
    bytes: &[u8],
    stop: Option<&AtomicBool>,
) -> io::Result<()> {
    let length = super::packet_header(bytes)?;
    let deadline = Instant::now() + READ_TIMEOUT;
    write_bounded(stream, &length, deadline, stop)?;
    write_bounded(stream, bytes, deadline, stop)
}

fn read_packet(
    stream: &mut UnixStream,
    stop: Option<&AtomicBool>,
    framed: bool,
) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + READ_TIMEOUT;
    let mut length = [0; 4];
    let size = if framed { 4 } else { 2 };
    read_bounded(stream, &mut length[..size], deadline, stop)?;
    let length = u32::from_le_bytes(length) as usize;
    let limit = if framed {
        crate::MAXIMUM_MESSAGE_BYTES
    } else {
        MAX_REQUEST
    };
    if length == 0 || length > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut request = vec![0; length];
    read_bounded(stream, &mut request, deadline, stop)?;
    Ok(request)
}

fn read_bounded(
    stream: &mut UnixStream,
    buffer: &mut [u8],
    deadline: Instant,
    stop: Option<&AtomicBool>,
) -> io::Result<()> {
    transfer(
        stream,
        buffer.len(),
        deadline,
        stop,
        libc::POLLIN,
        |stream, range| match stream.read(&mut buffer[range])? {
            0 => Err(io::ErrorKind::UnexpectedEof.into()),
            count => Ok(count),
        },
    )
}

fn write_bounded(
    stream: &mut UnixStream,
    bytes: &[u8],
    deadline: Instant,
    stop: Option<&AtomicBool>,
) -> io::Result<()> {
    transfer(
        stream,
        bytes.len(),
        deadline,
        stop,
        libc::POLLOUT,
        |stream, range| match stream.write(&bytes[range])? {
            0 => Err(io::ErrorKind::WriteZero.into()),
            count => Ok(count),
        },
    )
}

/// The socket is nonblocking on both sides. A full kernel buffer is temporary
/// and all chunks share the original operation deadline.
fn transfer(
    stream: &mut UnixStream,
    len: usize,
    deadline: Instant,
    stop: Option<&AtomicBool>,
    events: libc::c_short,
    mut operation: impl FnMut(&mut UnixStream, Range<usize>) -> io::Result<usize>,
) -> io::Result<()> {
    let mut offset = 0;
    while offset < len {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let end = offset.saturating_add(IO_CHUNK).min(len);
        match operation(stream, offset..end) {
            Ok(count) => offset += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut descriptor = libc::pollfd {
                    fd: stream.as_raw_fd(),
                    events,
                    revents: 0,
                };
                let wait = remaining.min(POLL_INTERVAL).as_millis().max(1) as libc::c_int;
                // SAFETY: The live stream owns the descriptor during this synchronous call.
                if unsafe { libc::poll(&mut descriptor, 1, wait) } < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framed_write_waits_for_a_slow_peer_to_drain_the_socket() {
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        reader.set_nonblocking(true).unwrap();
        let data = vec![b'x'; crate::MAXIMUM_MESSAGE_BYTES];
        let pending = thread::spawn(move || write_packet(&mut writer, &data, None));
        thread::sleep(POLL_INTERVAL);
        let received = read_packet(&mut reader, None, true).unwrap();
        pending.join().unwrap().unwrap();
        assert_eq!(received.len(), crate::MAXIMUM_MESSAGE_BYTES);
        assert!(received.iter().all(|byte| *byte == b'x'));
    }

    #[test]
    fn retains_ownership_and_delivers_a_full_request() {
        let profile = format!("desktop-test-{}", uuid::Uuid::new_v4());
        let socket = endpoint(&profile).unwrap();
        drop(UnixListener::bind(&socket).unwrap());
        let (sender, received) = std::sync::mpsc::sync_channel(1);
        let service = Service::bind(&profile, move |bytes| {
            sender.try_send(bytes.to_vec()).is_ok()
        })
        .unwrap();
        assert!(
            matches!(Service::bind(&profile, |_| false), Err(error) if error.kind() == io::ErrorKind::AddrInUse)
        );
        let message = vec![7; MAX_REQUEST];
        send(&profile, &message).unwrap();
        assert_eq!(received.recv_timeout(READ_TIMEOUT).unwrap(), message);
        drop(service);
        drop(Service::bind(&profile, |_| true).unwrap());
        fs::remove_file(socket.with_extension("lock")).unwrap();
    }
}
