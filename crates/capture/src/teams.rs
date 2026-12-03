use std::{io, sync::atomic::AtomicBool, time::Instant};

#[cfg(target_os = "macos")]
#[path = "teams/macos.rs"]
mod native;
#[cfg(windows)]
#[path = "teams/windows.rs"]
mod native;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamsWindow {
    id: u64,
    process_id: u32,
    title: String,
}

impl TeamsWindow {
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn process_id(&self) -> u32 {
        self.process_id
    }

    pub fn id(&self) -> u64 {
        self.id
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlideRegion {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl SlideRegion {
    /// Edges are fractions of the chosen window, between 0 and 1 inclusive.
    pub fn new(left: f64, top: f64, right: f64, bottom: f64) -> io::Result<Self> {
        if [left, top, right, bottom]
            .into_iter()
            .all(|edge| (0.0..=1.0).contains(&edge))
            && right - left + f64::EPSILON >= 0.02
            && bottom - top + f64::EPSILON >= 0.02
        {
            return Ok(Self {
                left,
                top,
                right,
                bottom,
            });
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a rectangle inside the Teams preview.",
        ))
    }

    pub fn edges(self) -> [f64; 4] {
        [self.left, self.top, self.right, self.bottom]
    }

    pub fn pixels(self, width: u32, height: u32) -> io::Result<PixelRegion> {
        validate_frame_dimensions(width, height)?;
        // Round toward the interior so a scaled preview cannot include adjacent pixels.
        let x = (self.left * f64::from(width)).ceil() as u32;
        let y = (self.top * f64::from(height)).ceil() as u32;
        let right = (self.right * f64::from(width)).floor() as u32;
        let bottom = (self.bottom * f64::from(height)).floor() as u32;
        if right <= x || bottom <= y {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The selected crop contains no whole pixels.",
            ));
        }
        Ok(PixelRegion {
            x,
            y,
            width: right - x,
            height: bottom - y,
        })
    }
}

pub struct SlideFrame {
    pub width: u32,
    pub height: u32,
    /// Window dimensions before cropping.
    pub source_size: (u32, u32),
    /// Four bytes per pixel, top to bottom, with no row padding.
    pub bgra: Vec<u8>,
    pub captured_at: Instant,
}

pub const fn supports_teams_slides() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// List eligible Teams windows only. Call on a background worker after opening the picker.
pub fn teams_windows() -> io::Result<Vec<TeamsWindow>> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        native::list()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err(unsupported())
    }
}

/// Read a provisional speaking label from the exact selected native Teams window. Call this on
/// a cancellable background worker; UI Automation and Accessibility providers may respond slowly.
pub fn teams_speaker_name(target: &TeamsWindow) -> io::Result<Option<String>> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        native::speaker_name(target)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = target;
        Err(unsupported())
    }
}

#[cfg(any(test, windows, target_os = "macos"))]
fn parse_speaking_label(label: &str) -> Option<String> {
    if label.encode_utf16().count() > 190 || label.chars().any(char::is_control) {
        return None;
    }
    let name = label
        .strip_prefix("Speaking: ")
        .or_else(|| label.strip_suffix(" is speaking."))
        .or_else(|| label.strip_suffix(" is speaking"))
        .or_else(|| label.strip_suffix(" parle."))
        .or_else(|| label.strip_suffix(" parle"))?
        .trim();
    let length = name.encode_utf16().count();
    (length > 0 && length <= 160 && !name.chars().any(char::is_control)).then(|| name.to_owned())
}

/// Native capture resources stay on the worker that opened the chosen window.
pub struct TeamsSlideSource {
    #[cfg(any(windows, target_os = "macos"))]
    source: native::Source,
}

impl TeamsSlideSource {
    pub fn open(target: &TeamsWindow, cancelled: &AtomicBool) -> io::Result<Self> {
        #[cfg(any(windows, target_os = "macos"))]
        {
            native::Source::open(target, cancelled).map(|source| Self { source })
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (target, cancelled);
            Err(unsupported())
        }
    }

    pub fn frame(
        &mut self,
        region: Option<SlideRegion>,
        cancelled: &AtomicBool,
    ) -> io::Result<Option<SlideFrame>> {
        #[cfg(any(windows, target_os = "macos"))]
        {
            self.source.frame(region, cancelled)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (region, cancelled);
            Err(unsupported())
        }
    }
}

fn validate_frame_dimensions(width: u32, height: u32) -> io::Result<()> {
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 33_554_432 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The Teams window is too large or empty.",
        ));
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "Teams window capture requires Windows or macOS.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_crop_stays_inside_the_approved_edges() {
        let crop = SlideRegion::new(0.13, 0.27, 0.88, 0.95).unwrap();
        assert_eq!(
            crop.pixels(50, 25).unwrap(),
            PixelRegion {
                x: 7,
                y: 7,
                width: 37,
                height: 16
            }
        );
        assert!(SlideRegion::new(0.25, 0.3, 0.26, 0.81).is_err());
        assert!(SlideRegion::new(0.0, f64::NAN, 1.0, 1.0).is_err());
        assert!(SlideRegion::new(0.0, 0.0, 1.01, 1.0).is_err());
        assert!(crop.pixels(32_768, 32_768).is_err());
    }

    #[test]
    fn speaking_label_parser_accepts_only_the_three_explicit_patterns() {
        assert_eq!(
            parse_speaking_label("Alex is speaking"),
            Some("Alex".into())
        );
        assert_eq!(
            parse_speaking_label("Alex is speaking."),
            Some("Alex".into())
        );
        assert_eq!(
            parse_speaking_label("Speaking: Blair"),
            Some("Blair".into())
        );
        assert_eq!(parse_speaking_label("Zoé parle."), Some("Zoé".into()));
        assert_eq!(parse_speaking_label("Zoé parle"), Some("Zoé".into()));
        let too_long = format!("{} is speaking", "A".repeat(161));
        for label in [
            "",
            "Speaking:",
            "Alex is speaking now",
            " is speaking",
            "Speaking: \nAlex",
            too_long.as_str(),
        ] {
            assert_eq!(parse_speaking_label(label), None, "{label:?}");
        }
        assert_eq!(
            parse_speaking_label("The meeting is speaking."),
            Some("The meeting".into())
        );
        assert_eq!(
            parse_speaking_label("Alex is speaking. Blair parle."),
            Some("Alex is speaking. Blair".into())
        );
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "requires an explicitly named synthetic ms-teams window running on Windows"]
    fn real_teams_window_crop() {
        use std::{thread, time::Duration};

        let title = std::env::var("LOCALSCRIBE_TEST_TEAMS_TITLE").unwrap();
        let decoy = std::env::var("LOCALSCRIBE_TEST_TEAMS_DECOY_TITLE").unwrap();
        let commands =
            std::path::PathBuf::from(std::env::var_os("LOCALSCRIBE_TEST_TEAMS_COMMAND").unwrap());
        let windows = teams_windows().unwrap();
        assert!(windows.iter().all(|window| window.title() != decoy));
        let target = windows
            .iter()
            .find(|window| window.title() == title)
            .expect("synthetic Teams fixture");
        let cancelled = AtomicBool::new(false);
        let crop = SlideRegion::new(0.30, 0.30, 0.70, 0.70).unwrap();
        let wait_frame = |source: &mut TeamsSlideSource, region| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                if let Some(frame) = source.frame(region, &cancelled).unwrap() {
                    return frame;
                }
                assert!(
                    Instant::now() < deadline,
                    "native fixture produced no frame"
                );
                thread::sleep(Duration::from_millis(25));
            }
        };
        let magenta = |pixel: &[u8; 4]| pixel[0] > 150 && pixel[1] < 100 && pixel[2] > 150;
        for _ in 0..3 {
            let mut source = TeamsSlideSource::open(target, &cancelled).unwrap();
            let preview = wait_frame(&mut source, None);
            let (preview_pixels, _) = preview.bgra.as_chunks::<4>();
            assert!(preview_pixels.iter().any(magenta));
            drop(source);

            let mut source = TeamsSlideSource::open(target, &cancelled).unwrap();
            let slide = wait_frame(&mut source, Some(crop));
            assert_eq!(slide.source_size, preview.source_size);
            let expected = crop
                .pixels(slide.source_size.0, slide.source_size.1)
                .unwrap();
            assert_eq!(
                (slide.width, slide.height),
                (expected.width, expected.height)
            );
            let (slide_pixels, _) = slide.bgra.as_chunks::<4>();
            assert!(!slide_pixels.iter().any(magenta));
            let age = Instant::now()
                .checked_duration_since(slide.captured_at)
                .unwrap();
            assert!(age < Duration::from_millis(2500));
        }

        let mut changed = TeamsSlideSource::open(target, &cancelled).unwrap();
        let slide = wait_frame(&mut changed, Some(crop));
        assert!(slide.width > 0);
        std::fs::write(commands, "resize").unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if changed.frame(Some(crop), &cancelled).is_err() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "a resized target must invalidate the crop"
            );
            thread::sleep(Duration::from_millis(35));
        }
    }
}
