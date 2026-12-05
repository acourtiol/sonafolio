use super::{IO_CHUNK, MAX_REQUEST, POLL_INTERVAL, READ_TIMEOUT};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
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
                            let result = receive_one(&mut stream, &stop, framed, &receive);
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
    stream.set_write_timeout(Some(READ_TIMEOUT))?;
    stream.write_all(&(request.len() as u16).to_le_bytes())?;
    stream.write_all(request)?;
    let mut response = [0];
    read_bounded(&mut stream, &mut response, None)?;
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
            Ok(stream) => return Ok(stream),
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
    stream.set_write_timeout(Some(READ_TIMEOUT))?;
    super::write_packet(&mut stream, request)?;
    read_packet(&mut stream, None, true)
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
    stream.set_write_timeout(Some(READ_TIMEOUT))?;
    let reply = receive(&request);
    if framed {
        super::write_packet(stream, &reply)
            .map_err(|error| io::Error::new(error.kind(), format!("write response: {error}")))
    } else {
        stream.write_all(&reply)
    }
}

fn read_packet(
    stream: &mut UnixStream,
    stop: Option<&AtomicBool>,
    framed: bool,
) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    let size = if framed { 4 } else { 2 };
    read_bounded(stream, &mut length[..size], stop)?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > crate::MAXIMUM_MESSAGE_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut request = vec![0; length];
    read_bounded(stream, &mut request, stop)?;
    Ok(request)
}

fn read_bounded(
    stream: &mut UnixStream,
    mut buffer: &mut [u8],
    stop: Option<&AtomicBool>,
) -> io::Result<()> {
    stream.set_read_timeout(Some(POLL_INTERVAL))?;
    let deadline = Instant::now() + READ_TIMEOUT;
    while !buffer.is_empty() {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        // Use the same transfer bound on both sides of the Unix stream.
        let chunk = buffer.len().min(IO_CHUNK);
        match stream.read(&mut buffer[..chunk]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => buffer = &mut buffer[count..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
