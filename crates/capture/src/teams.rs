use std::{io, sync::atomic::AtomicBool, time::Instant};

#[cfg(target_os = "macos")]
#[path = "teams/macos.rs"]
mod native;
#[cfg(target_os = "linux")]
#[path = "teams/linux.rs"]
mod native;
#[cfg(windows)]
#[path = "teams/windows.rs"]
mod native;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureWindow {
    id: u64,
    process_id: u32,
    title: String,
    application_id: String,
    application: String,
}

impl CaptureWindow {
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn process_id(&self) -> u32 {
        self.process_id
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn application(&self) -> &str {
        &self.application
    }

    pub fn application_id(&self) -> &str {
        &self.application_id
    }
}

/// Compatibility for existing integrations which exposed Teams-only window targets.
pub type TeamsWindow = CaptureWindow;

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
            "Choose a rectangle inside the window preview.",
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

pub const fn supports_presentations() -> bool {
    cfg!(any(target_os = "linux", windows, target_os = "macos"))
}

pub const fn supports_teams_slides() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// List eligible visible application windows only. Call after the user opens the picker.
pub fn presentation_windows() -> io::Result<Vec<CaptureWindow>> {
    #[cfg(any(target_os = "linux", windows, target_os = "macos"))]
    {
        native::list(false)
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        Err(unsupported())
    }
}

/// Keep the legacy Teams-only picker available to older callers.
pub fn teams_windows() -> io::Result<Vec<TeamsWindow>> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        native::list(true)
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
fn is_speaking_label(label: &str) -> bool {
    label.starts_with("Speaking: ")
        || [
            " is speaking.",
            " is speaking",
            " prend la parole.",
            " prend la parole",
            " parle.",
            " parle",
        ]
        .iter()
        .any(|suffix| label.ends_with(suffix))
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
        .or_else(|| label.strip_suffix(" prend la parole."))
        .or_else(|| label.strip_suffix(" prend la parole"))
        .or_else(|| label.strip_suffix(" parle."))
        .or_else(|| label.strip_suffix(" parle"))?
        .trim();
    let length = name.encode_utf16().count();
    let folded = name.to_lowercase();
    let non_person = matches!(
        folded.as_str(),
        "i" | "me"
            | "myself"
            | "you"
            | "self"
            | "unknown"
            | "unknown speaker"
            | "speaker"
            | "participant"
            | "the meeting"
            | "meeting"
            | "someone"
            | "je"
            | "moi"
            | "vous"
            | "inconnu"
            | "inconnue"
            | "intervenant"
            | "intervenante"
            | "participante"
            | "la réunion"
            | "réunion"
    );
    let composite = [
        " is speaking",
        "speaking:",
        " parle",
        " prend la parole",
        " and ",
        " et ",
    ]
    .iter()
    .any(|phrase| folded.contains(phrase));
    (length > 0
        && length <= 160
        && !name.chars().any(char::is_control)
        && !name.contains([':', ';'])
        && !non_person
        && !composite)
        .then(|| name.to_owned())
}

/// Native capture resources stay on the worker that opened the chosen window.
pub struct PresentationSource {
    #[cfg(any(target_os = "linux", windows, target_os = "macos"))]
    source: native::Source,
}

impl PresentationSource {
    pub fn open(target: &CaptureWindow, cancelled: &AtomicBool) -> io::Result<Self> {
        #[cfg(any(target_os = "linux", windows, target_os = "macos"))]
        {
            native::Source::open(target, cancelled).map(|source| Self { source })
        }
        #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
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
        #[cfg(any(target_os = "linux", windows, target_os = "macos"))]
        {
            self.source.frame(region, cancelled)
        }
        #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
        {
            let _ = (region, cancelled);
            Err(unsupported())
        }
    }
}

pub type TeamsSlideSource = PresentationSource;

fn validate_frame_dimensions(width: u32, height: u32) -> io::Result<()> {
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 33_554_432 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The selected window is too large or empty.",
        ));
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "Presentation window capture requires Windows or macOS.",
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
    fn speaking_label_parser_requires_one_explicit_person_label() {
        assert!(is_speaking_label("Unknown speaker is speaking"));
        assert!(is_speaking_label("Alex is speaking. Blair parle."));
        assert!(!is_speaking_label("Alex"));
        assert!(!is_speaking_label("Alex is speaking now"));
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
        assert_eq!(
            parse_speaking_label("Zoé prend la parole."),
            Some("Zoé".into())
        );
        let too_long = format!("{} is speaking", "A".repeat(161));
        for label in [
            "",
            "Speaking:",
            "Alex is speaking now",
            " is speaking",
            "Speaking: \nAlex",
            "The meeting is speaking.",
            "Alex is speaking. Blair parle.",
            "Speaking: Alex is speaking",
            "Speaking: Alex and Blair",
            "Unknown speaker is speaking",
            "Vous prenez la parole",
            "Vous prend la parole",
            "Alex prend la parole maintenant",
            too_long.as_str(),
        ] {
            assert_eq!(parse_speaking_label(label), None, "{label:?}");
        }
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "requires the isolated synthetic Windows accessibility fixture"]
    fn synthetic_teams_speaker_windows() {
        use std::{process::Command, thread, time::Duration};

        struct Fixture(std::process::Child);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let fixture = std::env::var_os("SONAFOLIO_TEST_TEAMS_SPEAKER_FIXTURE")
            .expect("path to synthetic ms-teams.exe fixture");
        for (scenario, expected) in [
            ("single", Some("Alex")),
            ("hidden", Some("Alex")),
            ("scoped", Some("Alex")),
            ("simultaneous", None),
            ("pinned", None),
            ("room", Some("Conference Room")),
            ("room-and-person", None),
            ("aggregated", None),
            ("self", None),
            ("french", Some("Zoé")),
            ("duplicate", None),
            ("unknown-speaker", None),
            ("silent-person", Some("Alex")),
            ("deep", None),
        ] {
            let handle_path = std::env::temp_dir().join(format!(
                "sonafolio-teams-fixture-{}-{scenario}.txt",
                std::process::id()
            ));
            let _ = std::fs::remove_file(&handle_path);
            let child = Fixture(
                Command::new(&fixture)
                    .arg(scenario)
                    .env("SONAFOLIO_TEST_TEAMS_HANDLE", &handle_path)
                    .spawn()
                    .unwrap(),
            );
            let deadline = Instant::now() + Duration::from_secs(8);
            let hwnd = loop {
                if let Ok(value) = std::fs::read_to_string(&handle_path) {
                    break value.trim().parse::<u64>().expect("fixture HWND");
                }
                assert!(
                    Instant::now() < deadline,
                    "fixture window did not appear: {scenario}"
                );
                thread::sleep(Duration::from_millis(100));
            };
            let _ = std::fs::remove_file(handle_path);
            let target = CaptureWindow {
                id: hwnd,
                process_id: child.0.id(),
                title: format!("Sonafolio synthetic Teams {scenario}"),
                application_id: "ms-teams".into(),
                application: "Microsoft Teams".into(),
            };
            let observed = match teams_speaker_name(&target) {
                Ok(name) => Ok(name),
                Err(error) if std::env::var_os("SONAFOLIO_TEST_PRIVATE_DESKTOP").is_some() => {
                    eprintln!(
                        "Private desktop cannot validate window eligibility ({error}); exercising the same UIA reader directly."
                    );
                    native::fixture_speaker_name(&target)
                }
                Err(error) => Err(error),
            };
            if scenario == "deep" {
                assert!(observed.is_err(), "depth cut must fail closed");
            } else {
                assert_eq!(observed.unwrap().as_deref(), expected, "{scenario}");
            }
        }
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "requires an explicitly named synthetic ms-teams window running on Windows"]
    fn real_teams_window_crop() {
        use std::{thread, time::Duration};

        let title = std::env::var("SONAFOLIO_TEST_TEAMS_TITLE").unwrap();
        let decoy = std::env::var("SONAFOLIO_TEST_TEAMS_DECOY_TITLE").unwrap();
        let commands =
            std::path::PathBuf::from(std::env::var_os("SONAFOLIO_TEST_TEAMS_COMMAND").unwrap());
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
