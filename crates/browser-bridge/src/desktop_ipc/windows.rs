use super::{MAX_REQUEST, POLL_INTERVAL, READ_TIMEOUT};
use crate::transport;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::windows::io::AsRawHandle,
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Instant,
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;

pub struct Service {
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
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
        let endpoint = transport::private_endpoint(name)?;
        let listener = transport::bind_named(&endpoint)?;
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopping);
        let worker = thread::Builder::new()
            .name("sonafolio-desktop-ipc".into())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok(mut pipe) => {
                            let _ = receive_one(&mut pipe, &stop, framed, &receive);
                        }
                        Err(_) => thread::sleep(POLL_INTERVAL),
                    }
                }
            })?;
        Ok(Self {
            stopping,
            worker: Some(worker),
        })
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            while !worker.is_finished() {
                transport::cancel_listener(worker.as_raw_handle() as _);
                thread::sleep(POLL_INTERVAL);
            }
            let _ = worker.join();
        }
    }
}

pub fn send(name: &str, request: &[u8]) -> io::Result<()> {
    if request.is_empty() || request.len() > MAX_REQUEST {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut pipe = connect(name)?;
    let mut frame = Vec::with_capacity(2 + request.len());
    frame.extend_from_slice(&(request.len() as u16).to_le_bytes());
    frame.extend_from_slice(request);
    pipe.write_all(&frame)?;
    let mut response = [0];
    read_bounded(&mut pipe, &mut response, None)?;
    if response != [1] {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    Ok(())
}

fn connect(name: &str) -> io::Result<File> {
    transport::connect_named(&transport::private_endpoint(name)?)
}

pub fn exchange(name: &str, request: &[u8]) -> io::Result<Vec<u8>> {
    let mut pipe = connect(name)?;
    super::write_packet(&mut pipe, request)?;
    read_packet(&mut pipe, None, true)
}

fn receive_one(
    pipe: &mut File,
    stop: &AtomicBool,
    framed: bool,
    receive: &impl Fn(&[u8]) -> Vec<u8>,
) -> io::Result<()> {
    let request = read_packet(pipe, Some(stop), framed)?;
    let reply = receive(&request);
    if framed {
        super::write_packet(pipe, &reply)
    } else {
        pipe.write_all(&reply)
    }
}

fn read_packet(pipe: &mut File, stop: Option<&AtomicBool>, framed: bool) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    let size = if framed { 4 } else { 2 };
    read_bounded(pipe, &mut length[..size], stop)?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > crate::MAXIMUM_MESSAGE_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut request = vec![0; length];
    read_bounded(pipe, &mut request, stop)?;
    Ok(request)
}

fn read_bounded(pipe: &mut File, bytes: &mut [u8], stop: Option<&AtomicBool>) -> io::Result<()> {
    let deadline = Instant::now() + READ_TIMEOUT;
    let mut offset = 0;
    while Instant::now() < deadline {
        if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut available = 0;
        let ok = unsafe {
            PeekNamedPipe(
                pipe.as_raw_handle() as _,
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if available != 0 {
            let end = offset + (available as usize).min(bytes.len() - offset);
            pipe.read_exact(&mut bytes[offset..end])?;
            offset = end;
            if offset == bytes.len() {
                return Ok(());
            }
        } else {
            thread::sleep(POLL_INTERVAL);
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_user_service_reserves_endpoint_and_acknowledges_delivery() {
        let name = format!("desktop-test-{}", uuid::Uuid::new_v4());
        let (sender, received) = std::sync::mpsc::sync_channel(1);
        let service =
            Service::bind(&name, move |bytes| sender.try_send(bytes.to_vec()).is_ok()).unwrap();
        assert!(
            matches!(Service::bind(&name, |_| true), Err(error) if error.kind() == io::ErrorKind::AddrInUse)
        );
        send(&name, b"sample").unwrap();
        assert_eq!(received.recv_timeout(READ_TIMEOUT).unwrap(), b"sample");
        let large_request = vec![3; MAX_REQUEST];
        send(&name, &large_request).unwrap();
        assert_eq!(received.recv_timeout(READ_TIMEOUT).unwrap(), large_request);
        assert!(send(&name, &[0; MAX_REQUEST + 1]).is_err());
        drop(service);
        assert!(Service::bind(&name, |_| true).is_ok());
    }
}
