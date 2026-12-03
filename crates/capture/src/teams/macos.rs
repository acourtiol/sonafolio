//! Window-scoped presentation capture for macOS 15 and later.
//!
//! ScreenCaptureKit callbacks retain no Objective-C object across threads. The callback turns
//! the returned image into an owned, bounded BGRA buffer immediately, and only that buffer is
//! sent back to the capture worker.

use block2::RcBlock;
use objc2::{
    AnyThread,
    rc::{Retained, autoreleasepool},
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::NSError;
use objc2_screen_capture_kit::{
    SCContentFilter, SCScreenshotManager, SCShareableContent, SCStreamConfiguration, SCWindow,
};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use super::{CaptureWindow, PixelRegion, SlideFrame, SlideRegion, validate_frame_dimensions};

#[path = "macos_speaker.rs"]
mod speaker;

pub(super) use speaker::speaker_name;

const TEAMS_BUNDLES: &[&str] = &["com.microsoft.teams2", "com.microsoft.teams"];
const CONTENT_TIMEOUT: Duration = Duration::from_secs(8);
const SHOT_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(40);
const PERMISSION_HELP: &str = "Allow Sonafolio in System Settings > Privacy & Security > Screen & System Audio Recording, then reopen the presentation picker.";

type Geometry = (f64, f64);
type CapturedPixels = (Geometry, u32, u32, Vec<u8>, Instant);
type ScreenshotMessage = io::Result<CapturedPixels>;
pub(super) fn list(teams_only: bool) -> io::Result<Vec<CaptureWindow>> {
    let (sender, receiver) = mpsc::channel();
    let callback = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let result = autoreleasepool(|_| {
                if !error.is_null() {
                    return Err(permission_error(error));
                }
                if content.is_null() {
                    return Err("ScreenCaptureKit returned no shareable content.".to_owned());
                }
                // SAFETY: ScreenCaptureKit keeps the callback arguments alive for the callback.
                Ok(unsafe { eligible_windows(&*content, teams_only) })
            });
            let _ = sender.send(result);
        },
    );

    // This call is intentionally made only when the user opens the presentation picker. ScreenCaptureKit
    // therefore requests screen-recording permission as part of the feature, not app startup.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true,
            true,
            &callback,
        );
    }
    receive_bounded(
        &receiver,
        CONTENT_TIMEOUT,
        None,
        "Presentation window enumeration",
    )?
    .map_err(|message| io::Error::new(io::ErrorKind::PermissionDenied, message))
}

pub(super) struct Source {
    id: u64,
    process_id: u32,
    application_id: String,
    title: String,
    geometry: Geometry,
    pixel_size: (u32, u32),
}

impl Source {
    pub(super) fn open(target: &CaptureWindow, cancelled: &AtomicBool) -> io::Result<Self> {
        if cancelled.load(Ordering::Acquire) {
            return Err(cancelled_error());
        }
        let (geometry, width, height, _, _) = capture(
            target.id(),
            target.process_id(),
            target.application_id().to_owned(),
            target.title().to_owned(),
            None,
            cancelled,
        )?;
        validate_frame_dimensions(width, height)?;
        Ok(Self {
            id: target.id(),
            process_id: target.process_id(),
            application_id: target.application_id().to_owned(),
            title: target.title().to_owned(),
            geometry,
            pixel_size: (width, height),
        })
    }

    pub(super) fn frame(
        &mut self,
        region: Option<SlideRegion>,
        cancelled: &AtomicBool,
    ) -> io::Result<Option<SlideFrame>> {
        if cancelled.load(Ordering::Acquire) {
            return Ok(None);
        }
        let (geometry, width, height, pixels, captured_at) = capture(
            self.id,
            self.process_id,
            self.application_id.clone(),
            self.title.clone(),
            region,
            cancelled,
        )?;
        if geometry != self.geometry || (width, height) != self.pixel_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The selected window changed size. Reopen the presentation preview before continuing.",
            ));
        }
        if cancelled.load(Ordering::Acquire) {
            return Ok(None);
        }
        let (frame_width, frame_height) = match region {
            Some(region) => {
                let crop = region.pixels(width, height)?;
                (crop.width, crop.height)
            }
            None => (width, height),
        };
        Ok(Some(SlideFrame {
            width: frame_width,
            height: frame_height,
            source_size: (width, height),
            bgra: pixels,
            captured_at,
        }))
    }
}

fn capture(
    window_id: u64,
    process_id: u32,
    application_id: String,
    title: String,
    region: Option<SlideRegion>,
    cancelled: &AtomicBool,
) -> io::Result<CapturedPixels> {
    let (sender, receiver) = mpsc::channel();
    let abandoned = Arc::new(AtomicBool::new(false));
    let abandoned_callback = abandoned.clone();
    let callback = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let result = autoreleasepool(|_| {
                if abandoned_callback.load(Ordering::Acquire) {
                    return Err(cancelled_error());
                }
                if !error.is_null() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        permission_error(error),
                    ));
                }
                if content.is_null() {
                    return Err(invalid_image(
                        "ScreenCaptureKit returned no shareable content.",
                    ));
                }
                // SAFETY: The object is valid for this completion callback. We use its windows only
                // inside this scope, including the nested screenshot callback.
                let content = unsafe { &*content };
                let Some((window, geometry)) =
                    find_window(content, window_id, process_id, &application_id, &title)
                else {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "The selected window closed or changed. Reopen the presentation preview.",
                    ));
                };
                request_screenshot(
                    &window,
                    geometry,
                    region,
                    sender.clone(),
                    abandoned_callback.clone(),
                )
            });
            if let Err(message) = result {
                let _ = sender.send(Err(message));
            }
        },
    );

    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true,
            true,
            &callback,
        );
    }
    let received = receive_bounded(
        &receiver,
        CONTENT_TIMEOUT + SHOT_TIMEOUT,
        Some(cancelled),
        "Presentation capture",
    );
    if received.is_err() {
        abandoned.store(true, Ordering::Release);
    }
    received?
}

fn request_screenshot(
    window: &SCWindow,
    geometry: Geometry,
    region: Option<SlideRegion>,
    sender: mpsc::Sender<ScreenshotMessage>,
    abandoned: Arc<AtomicBool>,
) -> io::Result<()> {
    // Desktop-independent filtering prevents pixels from other windows or the desktop from
    // entering the captured image. Cropping is applied to the returned CGImage in memory.
    let filter = unsafe {
        SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), window)
    };
    let scale = f64::from(unsafe { filter.pointPixelScale() });
    if !scale.is_finite() || scale <= 0.0 {
        return Err(invalid_image(
            "ScreenCaptureKit returned an invalid display scale.",
        ));
    }
    let (width, height) = (geometry.0 * scale, geometry.1 * scale);
    let limit = (3840.0 / width.max(height)).min(1.0);
    let (width, height) = (
        (width * limit).round() as u32,
        (height * limit).round() as u32,
    );
    validate_frame_dimensions(width, height)?;
    let config = unsafe { SCStreamConfiguration::new() };
    unsafe {
        config.setWidth(width as usize);
        config.setHeight(height as usize);
        config.setShowsCursor(false);
        config.setIgnoreShadowsSingleWindow(true);
    }
    // The request time is a conservative lower bound for this single-frame capture.
    let captured_at = Instant::now();
    let callback = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
        let result = autoreleasepool(|_| {
            if abandoned.load(Ordering::Acquire) {
                return Err(cancelled_error());
            }
            if !error.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    permission_error(error),
                ));
            }
            // SAFETY: ScreenCaptureKit supplies a borrowed image for the callback. Its
            // pixels are copied before returning and no Objective-C object leaves the block.
            let image = unsafe { image.as_ref() }
                .ok_or_else(|| invalid_image("ScreenCaptureKit returned an empty window image."))?;
            let (width, height, bgra) = normalize_image(image, region)?;
            Ok((geometry, width, height, bgra, captured_at))
        });
        let _ = sender.send(result);
    });
    unsafe {
        SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
            &filter,
            &config,
            Some(&callback),
        );
    }
    Ok(())
}

fn eligible_windows(content: &SCShareableContent, teams_only: bool) -> Vec<CaptureWindow> {
    let mut windows = Vec::new();
    for window in unsafe { content.windows() }.iter() {
        let Some(application) = (unsafe { window.owningApplication() }) else {
            continue;
        };
        let bundle = unsafe { application.bundleIdentifier() }.to_string();
        let process_id = match u32::try_from(unsafe { application.processID() }) {
            Ok(process_id) if process_id != std::process::id() => process_id,
            _ => continue,
        };
        if (teams_only && !TEAMS_BUNDLES.contains(&bundle.as_str()))
            || unsafe { window.windowLayer() } != 0
            || !unsafe { window.isOnScreen() }
        {
            continue;
        }
        let Some(title) = (unsafe { window.title() }) else {
            continue;
        };
        let title = title.to_string();
        if title.trim().is_empty() || valid_geometry(unsafe { window.frame() }).is_none() {
            continue;
        }
        windows.push(CaptureWindow {
            id: u64::from(unsafe { window.windowID() }),
            process_id,
            title,
            application: application_name(
                &bundle,
                &unsafe { application.applicationName() }.to_string(),
            ),
            application_id: bundle,
        });
    }
    windows.sort_by(|left, right| left.title.cmp(&right.title).then(left.id.cmp(&right.id)));
    windows
}

fn find_window(
    content: &SCShareableContent,
    window_id: u64,
    process_id: u32,
    application_id: &str,
    title: &str,
) -> Option<(Retained<SCWindow>, Geometry)> {
    for window in unsafe { content.windows() }.to_vec() {
        if !unsafe { window.isOnScreen() }
            || unsafe { window.windowLayer() } != 0
            || u64::from(unsafe { window.windowID() }) != window_id
        {
            continue;
        }
        let Some(application) = (unsafe { window.owningApplication() }) else {
            continue;
        };
        if u32::try_from(unsafe { application.processID() }).ok() != Some(process_id)
            || unsafe { application.bundleIdentifier() }.to_string() != application_id
            || unsafe { window.title() }.is_none_or(|current| current.to_string() != title)
        {
            continue;
        }
        let geometry = valid_geometry(unsafe { window.frame() })?;
        return Some((window, geometry));
    }
    None
}

fn application_name(bundle: &str, name: &str) -> String {
    match bundle {
        "com.microsoft.teams2" | "com.microsoft.teams" => "Microsoft Teams".to_owned(),
        "us.zoom.xos" => "Zoom".to_owned(),
        "com.google.Chrome" => "Google Chrome".to_owned(),
        "com.microsoft.edgemac" => "Microsoft Edge".to_owned(),
        "org.mozilla.firefox" => "Firefox".to_owned(),
        "com.tinyspeck.slackmacgap" => "Slack".to_owned(),
        _ if !name.trim().is_empty() => name.trim().to_owned(),
        _ if !bundle.trim().is_empty() => bundle
            .rsplit('.')
            .next()
            .unwrap_or(bundle)
            .replace('-', " "),
        _ => "Application".to_owned(),
    }
}

fn valid_geometry(rect: CGRect) -> Option<Geometry> {
    let geometry = (rect.size.width, rect.size.height);
    if [geometry.0, geometry.1]
        .into_iter()
        .all(|side| side.is_finite() && side >= 1.0)
    {
        Some(geometry)
    } else {
        None
    }
}

fn normalize_image(
    image: &CGImage,
    region: Option<SlideRegion>,
) -> io::Result<(u32, u32, Vec<u8>)> {
    let source_width = u32::try_from(CGImage::width(Some(image)))
        .map_err(|_| invalid_image("Image width is invalid."))?;
    let source_height = u32::try_from(CGImage::height(Some(image)))
        .map_err(|_| invalid_image("Image height is invalid."))?;
    validate_frame_dimensions(source_width, source_height)?;
    let output_bytes = (source_width as usize)
        .checked_mul(source_height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| invalid_image("The selected window image is too large."))?;
    let mut pixels = vec![0u8; output_bytes];
    let color_space = CGColorSpace::new_device_rgb()
        .ok_or_else(|| invalid_image("Could not create an RGB color space."))?;
    render_pixels(image, &color_space, &mut pixels)?;
    if let Some(region) = region {
        let crop = region.pixels(source_width, source_height)?;
        // Use the same normalized pixel rows as the preview, so crop coordinates
        // are independent of Quartz image and drawing coordinate conventions.
        pixels = crop_rows(&pixels, source_width, crop);
    }
    Ok((source_width, source_height, pixels))
}

fn crop_rows(pixels: &[u8], source_width: u32, crop: PixelRegion) -> Vec<u8> {
    let stride = source_width as usize * 4;
    let offset = crop.x as usize * 4;
    let row_bytes = crop.width as usize * 4;
    let mut scoped = Vec::with_capacity(row_bytes * crop.height as usize);
    for row in pixels
        .chunks_exact(stride)
        .skip(crop.y as usize)
        .take(crop.height as usize)
    {
        scoped.extend_from_slice(&row[offset..offset + row_bytes]);
    }
    scoped
}

fn render_pixels(image: &CGImage, color_space: &CGColorSpace, pixels: &mut [u8]) -> io::Result<()> {
    let width = CGImage::width(Some(image));
    let height = CGImage::height(Some(image));
    validate_frame_dimensions(
        u32::try_from(width).map_err(|_| invalid_image("Image width is invalid."))?,
        u32::try_from(height).map_err(|_| invalid_image("Image height is invalid."))?,
    )?;
    let expected_len = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| invalid_image("The selected window image is too large."))?;
    if pixels.len() != expected_len {
        return Err(invalid_image(
            "The selected window image buffer does not match its dimensions.",
        ));
    }
    let bitmap_info =
        CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
    let context = unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            Some(color_space),
            bitmap_info,
        )
    }
    .ok_or_else(|| invalid_image("Could not allocate the cropped image buffer."))?;
    let rect = CGRect::new(
        CGPoint::new(0.0, 0.0),
        CGSize::new(width as f64, height as f64),
    );
    CGContext::draw_image(Some(&context), rect, Some(image));
    Ok(())
}

fn receive_bounded<T>(
    receiver: &mpsc::Receiver<T>,
    timeout: Duration,
    cancelled: Option<&AtomicBool>,
    operation: &str,
) -> io::Result<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(cancelled_error());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{operation} timed out. {PERMISSION_HELP}"),
            ));
        }
        match receiver.recv_timeout(remaining.min(POLL_INTERVAL)) {
            Ok(value) => return Ok(value),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("{operation} ended before completing. {PERMISSION_HELP}"),
                ));
            }
        }
    }
}

fn permission_error(error: *mut NSError) -> String {
    let detail = if error.is_null() {
        "Screen recording permission may be unavailable.".to_owned()
    } else {
        // SAFETY: NSError remains valid for the duration of its completion callback.
        unsafe { (&*error).localizedDescription().to_string() }
    };
    format!("Could not access the selected window: {detail} {PERMISSION_HELP}")
}

fn invalid_image(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn cancelled_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        "Presentation window capture was cancelled.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_accepts_only_finite_nonempty_windows() {
        assert_eq!(
            valid_geometry(CGRect::new(
                CGPoint::new(-20.0, 10.0),
                CGSize::new(720.0, 480.0),
            )),
            Some((720.0, 480.0))
        );
        assert!(
            valid_geometry(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(0.0, 10.0),)).is_none()
        );
        assert!(
            valid_geometry(CGRect::new(
                CGPoint::new(0.0, 0.0),
                CGSize::new(f64::NAN, 10.0),
            ))
            .is_none()
        );
    }

    #[test]
    fn crop_uses_the_same_rows_as_the_preview() {
        let raw: Vec<u8> = (0..12).flat_map(|value| [value, 0, 0, 255]).collect();
        let crop = PixelRegion {
            x: 1,
            y: 1,
            width: 2,
            height: 2,
        };
        let scoped = crop_rows(&raw, 4, crop);
        let (pixels, _) = scoped.as_chunks::<4>();
        assert_eq!(
            pixels.iter().map(|pixel| pixel[0]).collect::<Vec<_>>(),
            [5, 6, 9, 10]
        );
    }
}
