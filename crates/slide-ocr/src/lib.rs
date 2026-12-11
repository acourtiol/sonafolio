//! Local text recognition for a saved slide image.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod system;
#[cfg(windows)]
#[path = "windows.rs"]
mod system;
mod tesseract;

const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_IMAGE_SIDE: u32 = 4096;
const MAX_TEXT_BYTES: usize = 128 * 1024;
const JOB_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Engine {
    #[default]
    Automatic,
    System,
    Tesseract,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Languages {
    #[default]
    FrenchAndEnglish,
    French,
    English,
}

impl Languages {
    pub fn tesseract_codes(self) -> &'static [&'static str] {
        match self {
            Self::FrenchAndEnglish => &["fra", "eng"],
            Self::French => &["fra"],
            Self::English => &["eng"],
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn language_codes(self) -> &'static [&'static str] {
        match self {
            Self::FrenchAndEnglish => &["fr", "en"],
            Self::French => &["fr"],
            Self::English => &["en"],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelData {
    #[default]
    Automatic,
    EngineDefault,
    Fast,
    Best,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub engine: Engine,
    pub languages: Languages,
    pub executable: Option<PathBuf>,
    pub model_data: ModelData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Windows,
    Vision,
    Tesseract,
}

#[derive(Clone, Copy, Debug)]
pub struct Availability {
    pub backend: Backend,
    pub covers_languages: bool,
}

pub struct Recognition {
    pub availability: Availability,
    pub text: String,
}

/// Keep one runtime for the application. Windows retains its OCR apartment between
/// checking installed languages and recognizing a slide on a worker thread.
#[derive(Default)]
pub struct Runtime {
    #[cfg(windows)]
    native: std::sync::OnceLock<Result<system::MtaLease, String>>,
}

impl Runtime {
    pub fn check(
        &self,
        settings: &Settings,
        model_roots: &[PathBuf],
        cancelled: &AtomicBool,
    ) -> io::Result<Availability> {
        Ok(select(self, settings, model_roots, cancelled)?.availability())
    }

    pub fn recognizer(
        &self,
        settings: &Settings,
        model_roots: &[PathBuf],
        cancelled: &AtomicBool,
    ) -> io::Result<Recognizer<'_>> {
        let selected = select(self, settings, model_roots, cancelled)?;
        Ok(Recognizer {
            selected,
            _runtime: self,
        })
    }
}

/// A checked engine that can be reused for several slides in the same notebook.
pub struct Recognizer<'runtime> {
    selected: Selected,
    _runtime: &'runtime Runtime,
}

impl Recognizer<'_> {
    /// Reads the exact image that was accepted into the notebook. A changed file cannot
    /// supply recognition results for the original slide, even if it is restored later.
    pub fn recognize(
        &self,
        image: &Path,
        expected_hash: &str,
        cancelled: &AtomicBool,
    ) -> io::Result<Recognition> {
        let availability = self.selected.availability();
        // The first accurate Vision request can spend extra time initializing the framework.
        let timeout = match availability.backend {
            Backend::Vision => Duration::from_secs(40),
            _ => JOB_TIMEOUT,
        };
        let deadline = Instant::now() + timeout;
        check_deadline(cancelled, deadline)?;
        let (bytes, format) = read_image(image, expected_hash)?;
        let text = match &self.selected {
            #[cfg(any(windows, target_os = "macos"))]
            Selected::System(_, selected) => {
                system::recognize(&bytes, format, selected, cancelled, deadline)?
            }
            Selected::Tesseract(runtime) => {
                let directory = tempfile::tempdir()?;
                let input = directory.path().join(match format {
                    image::ImageFormat::Png => "slide.png",
                    _ => "slide.jpg",
                });
                fs::write(&input, &bytes)?;
                runtime.recognize(&input, cancelled)?
            }
        };
        check_deadline(cancelled, deadline)?;
        let text = text.trim();
        if text.len() > MAX_TEXT_BYTES || text.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Slide text exceeds the supported size or contains invalid characters.",
            ));
        }
        Ok(Recognition {
            availability,
            text: text.to_owned(),
        })
    }
}

fn read_image(path: &Path, expected_hash: &str) -> io::Result<(Vec<u8>, image::ImageFormat)> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a saved slide file.",
        ));
    }
    let image = File::open(path)?;
    let mut bytes = Vec::new();
    image.take(MAX_IMAGE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The saved slide exceeds 16 MB.",
        ));
    }
    if !expected_hash.eq_ignore_ascii_case(&hex::encode(Sha256::digest(&bytes))) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The saved slide has changed.",
        ));
    }
    let reader = image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
    let Some(format @ (image::ImageFormat::Png | image::ImageFormat::Jpeg)) = reader.format()
    else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The saved slide must be a JPEG or PNG image.",
        ));
    };
    let (width, height) = reader.into_dimensions().map_err(io::Error::other)?;
    if width == 0 || height == 0 || width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The saved slide exceeds the supported dimensions.",
        ));
    }
    Ok((bytes, format))
}

enum Selected {
    #[cfg(any(windows, target_os = "macos"))]
    System(Availability, Vec<String>),
    Tesseract(tesseract::Tesseract),
}

impl Selected {
    fn availability(&self) -> Availability {
        match self {
            #[cfg(any(windows, target_os = "macos"))]
            Self::System(availability, _) => *availability,
            Self::Tesseract(_) => Availability {
                backend: Backend::Tesseract,
                covers_languages: true,
            },
        }
    }
}

fn select(
    runtime: &Runtime,
    settings: &Settings,
    model_roots: &[PathBuf],
    cancelled: &AtomicBool,
) -> io::Result<Selected> {
    let deadline = Instant::now() + JOB_TIMEOUT;
    check_deadline(cancelled, deadline)?;
    let pinned_data = matches!(settings.model_data, ModelData::Fast | ModelData::Best);
    let use_tesseract = || {
        let data_candidates = model_directories(settings, model_roots)?;
        tesseract::probe(
            settings.executable.as_deref(),
            settings.languages,
            &data_candidates,
            cancelled,
        )
        .map(Selected::Tesseract)
    };
    if settings.engine == Engine::Tesseract || (settings.engine == Engine::Automatic && pinned_data)
    {
        return use_tesseract();
    }
    let system = select_system(runtime, settings.languages);
    if settings.engine == Engine::System
        || system
            .as_ref()
            .is_ok_and(|engine| engine.availability().covers_languages)
    {
        return system;
    }
    match (system, use_tesseract()) {
        (_, Ok(engine)) => Ok(engine),
        (_, Err(error)) if error.kind() == io::ErrorKind::Interrupted => Err(error),
        (Ok(system), Err(_)) => Ok(system),
        (Err(system), Err(other)) => Err(io::Error::other(format!("{system} {other}"))),
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn select_system(_runtime: &Runtime, languages: Languages) -> io::Result<Selected> {
    #[cfg(windows)]
    _runtime
        .native
        .get_or_init(|| system::MtaLease::new().map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| io::Error::other(error.clone()))?;
    let installed = system::available()?;
    if installed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Install an OCR language in system settings.",
        ));
    }
    let requested = languages.language_codes();
    let selected = requested
        .iter()
        .filter_map(|code| {
            installed
                .iter()
                .find(|tag| language_matches(tag, code))
                .cloned()
        })
        .collect::<Vec<_>>();
    let availability = Availability {
        backend: system::BACKEND,
        covers_languages: requested.len() == selected.len(),
    };
    if selected.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Install OCR support for the selected slide language.",
        ));
    }
    Ok(Selected::System(availability, selected))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn select_system(_: &Runtime, _: Languages) -> io::Result<Selected> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "System slide recognition is unavailable on this platform.",
    ))
}

#[cfg(any(windows, target_os = "macos"))]
fn language_matches(tag: &str, code: &str) -> bool {
    tag.split(['-', '_'])
        .next()
        .is_some_and(|language| language.eq_ignore_ascii_case(code))
}

fn model_directories(settings: &Settings, roots: &[PathBuf]) -> io::Result<Vec<Option<PathBuf>>> {
    let families: &[&str] = match settings.model_data {
        ModelData::Automatic => &["fast", "best"],
        ModelData::EngineDefault => &[],
        ModelData::Fast => &["fast"],
        ModelData::Best => &["best"],
    };
    let mut candidates: Vec<Option<PathBuf>> = Vec::new();
    for family in families {
        for root in roots {
            let directory = root.join("tessdata").join(family);
            if settings.languages.tesseract_codes().iter().all(|language| {
                directory
                    .join(format!("{language}.traineddata"))
                    .metadata()
                    .is_ok_and(|file| file.is_file() && file.len() > 0)
            }) && !candidates
                .iter()
                .any(|entry| entry.as_ref() == Some(&directory))
            {
                candidates.push(Some(directory));
            }
        }
    }
    if matches!(
        settings.model_data,
        ModelData::Automatic | ModelData::EngineDefault
    ) {
        candidates.push(None);
    } else if candidates.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Download this slide language pack in Sonafolio Settings.",
        ));
    }
    Ok(candidates)
}

fn check_deadline(cancelled: &AtomicBool, deadline: Instant) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Slide text recognition was cancelled.",
        ));
    }
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Slide text recognition timed out.",
        ));
    }
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
fn push_line(output: &mut String, line: &str) -> io::Result<()> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(());
    }
    let separator = usize::from(!output.is_empty());
    if output.len() + separator + line.len() > MAX_TEXT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Slide text was too long.",
        ));
    }
    if separator != 0 {
        output.push('\n');
    }
    output.push_str(line);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_exact_saved_image() {
        let directory = tempfile::tempdir().unwrap();
        let slide = directory.path().join("slide.png");
        image::GrayImage::new(2, 2).save(&slide).unwrap();
        let bytes = fs::read(&slide).unwrap();
        let hash = hex::encode(Sha256::digest(&bytes));
        let (snapshot, format) = read_image(&slide, &hash).unwrap();
        assert_eq!(format, image::ImageFormat::Png);
        assert_eq!(snapshot, bytes);

        image::GrayImage::new(3, 3).save(&slide).unwrap();
        assert_eq!(
            read_image(&slide, &hash).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn picks_complete_managed_language_packs_and_honors_a_pinned_pack() {
        let root = tempfile::tempdir().unwrap();
        let roots = [root.path().to_owned()];
        let fast = root.path().join("tessdata/fast");
        let best = root.path().join("tessdata/best");
        for directory in [&fast, &best] {
            fs::create_dir_all(directory).unwrap();
            fs::write(directory.join("fra.traineddata"), b"fixture").unwrap();
        }
        fs::write(best.join("eng.traineddata"), b"fixture").unwrap();
        let mut settings = Settings::default();
        assert_eq!(
            model_directories(&settings, &roots).unwrap(),
            [Some(best), None]
        );
        settings.model_data = ModelData::Fast;
        assert_eq!(
            model_directories(&settings, &roots).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        settings.languages = Languages::French;
        assert_eq!(model_directories(&settings, &roots).unwrap(), [Some(fast)]);
    }

    #[test]
    #[ignore = "requires real system OCR or a configured Tesseract 5 and a bilingual slide fixture"]
    fn real_slide_recognition() {
        let fixture = PathBuf::from(std::env::var_os("SONAFOLIO_TEST_SLIDE").unwrap());
        let configured = std::env::var_os("SONAFOLIO_TEST_TESSERACT").map(PathBuf::from);
        let settings = Settings {
            engine: if configured.is_some() {
                Engine::Tesseract
            } else {
                Engine::System
            },
            executable: configured,
            ..Settings::default()
        };
        let hash = hex::encode(Sha256::digest(fs::read(&fixture).unwrap()));
        let stop = AtomicBool::new(false);
        let runtime = Runtime::default();
        let checked = runtime.check(&settings, &[], &stop).unwrap();
        let recognizer = runtime.recognizer(&settings, &[], &stop).unwrap();
        let result = recognizer.recognize(&fixture, &hash, &stop).unwrap();
        assert_eq!(result.availability.backend, checked.backend);
        eprintln!("{:?} read: {}", result.availability.backend, result.text);
        assert!(
            result.text.contains("Décision approuvée")
                && result.text.contains("Next meeting Friday")
        );
    }
}
