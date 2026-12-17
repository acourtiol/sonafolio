use super::*;
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::Duration;

pub(super) fn list(_: bool) -> io::Result<Vec<CaptureWindow>> {
    Ok(vec![CaptureWindow {
        id: 0,
        process_id: 0,
        title: "Zoom · Teams".into(),
        application_id: "org.freedesktop.portal.ScreenCast".into(),
        application: "PipeWire".into(),
    }])
}

pub(super) struct Source(Child);

impl Drop for Source {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Source {
    pub(super) fn open(_: &CaptureWindow, cancelled: &AtomicBool) -> io::Result<Self> {
        let mut source = Self(
            Command::new("/usr/bin/python3")
                .args(["-I", "-B", "-c", include_str!("portal.py")])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?,
        );
        let mut ready = [0; 2];
        source.read(&mut ready, cancelled, 120)?;
        if ready != *b"OK" {
            return Err(io::Error::other("Window selection failed"));
        }
        Ok(source)
    }

    fn read(&mut self, mut buf: &mut [u8], cancelled: &AtomicBool, seconds: u64) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let output = self.0.stdout.as_mut().unwrap();
        let start = Instant::now();
        while !buf.is_empty() {
            if cancelled.load(Ordering::Acquire) || start.elapsed() > Duration::from_secs(seconds) {
                return Err(io::Error::other("Window capture cancelled or timed out"));
            }
            let mut fd = libc::pollfd {
                fd: output.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: fd is a single initialized pollfd borrowed for this call.
            match unsafe { libc::poll(&mut fd, 1, 100) } {
                0 => continue,
                -1 => return Err(io::Error::last_os_error()),
                _ => {}
            }
            let n = output.read(buf)?;
            if n == 0 {
                return Err(io::Error::other(
                    "Window sharing ended. Check the desktop portal, Python GI, GStreamer and PipeWire.",
                ));
            }
            buf = &mut buf[n..];
        }
        Ok(())
    }

    pub(super) fn frame(
        &mut self,
        region: Option<SlideRegion>,
        cancelled: &AtomicBool,
    ) -> io::Result<Option<SlideFrame>> {
        self.0.stdin.as_mut().unwrap().write_all(b"F")?;
        let mut size = [0; 8];
        self.read(&mut size, cancelled, 5)?;
        if size == [0; 8] {
            return Ok(None);
        }
        let w = u32::from_le_bytes(size[..4].try_into().unwrap());
        let h = u32::from_le_bytes(size[4..].try_into().unwrap());
        validate_frame_dimensions(w, h)?;
        let captured_at = Instant::now();
        let mut bytes = vec![0; (w * h * 4) as usize];
        self.read(&mut bytes, cancelled, 5)?;
        let rect = region
            .unwrap_or(SlideRegion::new(0., 0., 1., 1.)?)
            .pixels(w, h)?;
        let mut bgra = Vec::with_capacity((rect.width * rect.height * 4) as usize);
        for y in rect.y..rect.y + rect.height {
            let at = ((y * w + rect.x) * 4) as usize;
            bgra.extend_from_slice(&bytes[at..at + (rect.width * 4) as usize]);
        }
        Ok(Some(SlideFrame {
            width: rect.width,
            height: rect.height,
            source_size: (w, h),
            bgra,
            captured_at,
        }))
    }
}
