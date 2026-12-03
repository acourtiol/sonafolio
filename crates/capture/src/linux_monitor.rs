use super::{AudioSource, CaptureEvent, build_typed, error};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{io, sync::mpsc::SyncSender, time::Instant};

pub(super) fn default_monitor() -> io::Result<cpal::Device> {
    let host = cpal::host_from_id(cpal::HostId::PulseAudio).map_err(error)?;
    let sink = host.default_output_device().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "No default playback device is available.",
        )
    })?;
    let monitor_name = format!("{}.monitor", sink.id().map_err(error)?.id());
    host.input_devices()
        .map_err(error)?
        .find(|device| device.id().is_ok_and(|id| id.id() == monitor_name))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "The playback monitor is unavailable.",
            )
        })
}

pub(super) fn start(epoch: Instant, sender: SyncSender<CaptureEvent>) -> io::Result<cpal::Stream> {
    let device = default_monitor()?;
    let supported = device.default_input_config().map_err(error)?;
    let config = supported.config();
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => {
            build_typed::<f32>(&device, &config, epoch, sender, AudioSource::System)
        }
        cpal::SampleFormat::I16 => {
            build_typed::<i16>(&device, &config, epoch, sender, AudioSource::System)
        }
        cpal::SampleFormat::U16 => {
            build_typed::<u16>(&device, &config, epoch, sender, AudioSource::System)
        }
        cpal::SampleFormat::I32 => {
            build_typed::<i32>(&device, &config, epoch, sender, AudioSource::System)
        }
        cpal::SampleFormat::U32 => {
            build_typed::<u32>(&device, &config, epoch, sender, AudioSource::System)
        }
        format => Err(error(format!(
            "Unsupported playback monitor format: {format}"
        ))),
    }?;
    stream.play().map_err(error)?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    #[ignore = "requires a live PulseAudio server and playback monitor"]
    fn monitor_captures_and_restarts() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(32);
        let mut capture =
            crate::Capture::start_without_microphone(crate::RemoteTarget::System, sender).unwrap();
        for _ in 0..2 {
            let event = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(
                matches!(event, CaptureEvent::Packet(packet) if packet.source == AudioSource::System && !packet.samples.is_empty())
            );
            capture.restart_remote(crate::RemoteTarget::System).unwrap();
            while receiver.try_recv().is_ok() {}
        }
    }

    #[test]
    #[ignore = "requires PULSE_SERVER to point to a nonexistent socket"]
    fn unavailable_server_returns_error() {
        let (sender, _) = std::sync::mpsc::sync_channel(4);
        assert!(start(Instant::now(), sender).is_err());
    }

    #[test]
    #[ignore = "terminates the PulseAudio server named by PULSE_SERVER; use an isolated server"]
    fn server_loss_reports_fault() {
        use std::process::Command;
        let (sender, receiver) = std::sync::mpsc::sync_channel(256);
        let _capture =
            crate::Capture::start_without_microphone(crate::RemoteTarget::System, sender).unwrap();
        assert!(
            Command::new("pactl")
                .arg("exit")
                .status()
                .unwrap()
                .success()
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if matches!(
                receiver.recv_timeout(Duration::from_millis(500)),
                Ok(CaptureEvent::Fault {
                    source: AudioSource::System,
                    ..
                })
            ) {
                return;
            }
        }
        panic!("lost playback server did not emit a system-audio fault");
    }

    #[test]
    #[ignore = "requires an isolated PulseAudio server with a null sink and pacat"]
    fn synthetic_tone_survives_restart() {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        let (sender, receiver) = std::sync::mpsc::sync_channel(256);
        let mut capture =
            crate::Capture::start_without_microphone(crate::RemoteTarget::System, sender).unwrap();
        for _ in 0..2 {
            let mut player = Command::new("pacat")
                .args([
                    "--playback",
                    "--raw",
                    "--rate=48000",
                    "--channels=1",
                    "--format=s16le",
                ])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let mut input = player.stdin.take().unwrap();
            let tone: Vec<u8> = (0..48000)
                .flat_map(|i| (((i as f32 * 0.0575959).sin() * 12000.0) as i16).to_le_bytes())
                .collect();
            std::thread::spawn(move || {
                let _ = input.write_all(&tone);
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut heard = false;
            while Instant::now() < deadline {
                if let Ok(CaptureEvent::Packet(packet)) =
                    receiver.recv_timeout(Duration::from_millis(500))
                    && packet.samples.iter().any(|sample| sample.abs() > 0.05)
                {
                    heard = true;
                    break;
                }
            }
            let _ = player.kill();
            let _ = player.wait();
            assert!(heard, "no synthetic audio received");
            capture.restart_remote(crate::RemoteTarget::System).unwrap();
            while receiver.try_recv().is_ok() {}
        }
    }
}
