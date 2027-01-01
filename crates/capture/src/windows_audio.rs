use crate::{error, input};
use std::{
    io,
    marker::PhantomData,
    sync::{OnceLock, mpsc},
    thread,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

pub(super) struct Apartment(PhantomData<*mut ()>);

impl Apartment {
    pub(super) fn initialize() -> io::Result<Self> {
        // SAFETY: the guard balances each successful initialization on this thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(|problem| error(format!("Could not initialize Windows audio: {problem}")))?;
        Ok(Self(PhantomData))
    }

    pub(super) fn for_microphone() -> io::Result<Self> {
        inventory_worker()?;
        Self::initialize()
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: Initialization succeeded, and the marker prevents dropping on another thread.
        unsafe { CoUninitialize() };
    }
}

type Reply = mpsc::SyncSender<io::Result<input::MicrophoneInventory>>;

pub(super) fn microphones() -> io::Result<input::MicrophoneInventory> {
    let (respond, answer) = mpsc::sync_channel(1);
    inventory_worker()?
        .send(respond)
        .map_err(|_| error("The Windows microphone inventory worker stopped."))?;
    answer
        .recv()
        .map_err(|_| error("The Windows microphone inventory worker stopped."))?
}

fn inventory_worker() -> io::Result<&'static mpsc::Sender<Reply>> {
    static WORKER: OnceLock<io::Result<mpsc::Sender<Reply>>> = OnceLock::new();
    WORKER
        .get_or_init(start_inventory_worker)
        .as_ref()
        .map_err(error)
}

fn start_inventory_worker() -> io::Result<mpsc::Sender<Reply>> {
    let (requests, receive) = mpsc::channel::<Reply>();
    let (ready, initialized) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("sonafolio-microphone-inventory".into())
        .spawn(move || match Apartment::initialize() {
            Ok(_apartment) => {
                let _ = ready.send(Ok(()));
                // CPAL caches the endpoint enumerator. Keep its process-wide MTA alive between
                // recordings and leave the Windows thread pool available to WASAPI activation.
                for request in receive {
                    let _ = request.send(input::enumerate_microphones());
                }
            }
            Err(error) => {
                let _ = ready.send(Err(error));
            }
        })?;
    initialized
        .recv()
        .map_err(|_| error("Could not start the Windows microphone inventory worker."))??;
    Ok(requests)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "reads native microphone metadata without opening an input stream"]
    fn native_microphone_inventory_leaves_the_calling_thread_available_for_mta() {
        thread::spawn(|| {
            let _ = input::microphones().unwrap();
            let _apartment = Apartment::initialize().unwrap();
        })
        .join()
        .unwrap();
    }
}
