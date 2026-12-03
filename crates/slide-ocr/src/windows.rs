use super::{Backend, check_deadline};
use std::{
    io,
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Security::Cryptography::CryptographicBuffer,
    Win32::{
        Foundation::RPC_E_CHANGED_MODE,
        System::{
            Com::{CO_MTA_USAGE_COOKIE, CoDecrementMTAUsage, CoIncrementMTAUsage},
            WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
        },
    },
    core::HSTRING,
};
use windows_future::AsyncStatus;

pub(super) const BACKEND: Backend = Backend::Windows;

pub(super) struct MtaLease(CO_MTA_USAGE_COOKIE);

// Windows explicitly permits releasing this one-use cookie from a different thread.
unsafe impl Send for MtaLease {}
unsafe impl Sync for MtaLease {}

impl MtaLease {
    pub(super) fn new() -> io::Result<Self> {
        // Keep the apartment and cached OCR factories alive across worker jobs.
        unsafe { CoIncrementMTAUsage() }
            .map(Self)
            .map_err(io::Error::other)
    }
}

impl Drop for MtaLease {
    fn drop(&mut self) {
        // This is the one successful registration owned by the application runtime.
        let _ = unsafe { CoDecrementMTAUsage(self.0) };
    }
}

pub(super) fn available() -> io::Result<Vec<String>> {
    let _runtime = Runtime::enter()?;
    let languages = OcrEngine::AvailableRecognizerLanguages().map_err(io::Error::other)?;
    languages
        .into_iter()
        .map(|language| {
            language
                .LanguageTag()
                .map(|tag| tag.to_string_lossy())
                .map_err(io::Error::other)
        })
        .collect()
}

pub(super) fn recognize(
    bytes: &[u8],
    format: image::ImageFormat,
    selected: &[String],
    cancelled: &AtomicBool,
    deadline: Instant,
) -> io::Result<String> {
    let _runtime = Runtime::enter()?;
    let preferred = sys_locale::get_locales().find_map(|locale| {
        let code = locale.split(['-', '_']).next()?;
        selected
            .iter()
            .find(|tag| super::language_matches(tag, code))
    });
    let engine = preferred
        .into_iter()
        .chain(selected.iter().filter(|tag| Some(*tag) != preferred))
        .find_map(|tag| {
            let language = Language::CreateLanguage(&HSTRING::from(tag)).ok()?;
            OcrEngine::TryCreateFromLanguage(&language).ok()
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Install an OCR language in Windows language settings.",
            )
        })?;

    let pixels = image::load_from_memory_with_format(bytes, format)
        .map_err(io::Error::other)?
        .into_rgba8();
    let (width, height) = pixels.dimensions();
    let max_dimension = OcrEngine::MaxImageDimension().map_err(io::Error::other)?;
    if width > max_dimension || height > max_dimension {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The slide exceeds the Windows OCR image limit.",
        ));
    }
    let mut bgra = pixels.into_raw();
    let (pixels, _) = bgra.as_chunks_mut::<4>();
    for pixel in pixels {
        pixel.swap(0, 2);
    }
    check_deadline(cancelled, deadline)?;
    let buffer = CryptographicBuffer::CreateFromByteArray(&bgra).map_err(io::Error::other)?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
        BitmapAlphaMode::Ignore,
    )
    .map_err(io::Error::other)?;
    let operation = engine.RecognizeAsync(&bitmap).map_err(io::Error::other)?;
    while operation.Status().map_err(io::Error::other)? == AsyncStatus::Started {
        if let Err(error) = check_deadline(cancelled, deadline) {
            let _ = operation.Cancel();
            return Err(error);
        }
        thread::sleep(Duration::from_millis(15));
    }
    let result = operation.GetResults().map_err(io::Error::other)?;
    let lines = result.Lines().map_err(io::Error::other)?;
    let mut text = String::new();
    for line in lines {
        let line = line.Text().map_err(io::Error::other)?;
        super::push_line(&mut text, &line.to_string_lossy())?;
    }
    Ok(text)
}

struct Runtime(bool);

impl Runtime {
    fn enter() -> io::Result<Self> {
        // An existing single-threaded apartment is also compatible with this WinRT class.
        let registration = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        match registration {
            Ok(()) => Ok(Self(true)),
            Err(error) if error.code() == RPC_E_CHANGED_MODE => Ok(Self(false)),
            Err(error) => Err(io::Error::other(error)),
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if self.0 {
            // Balance the successful registration on the same thread.
            unsafe { RoUninitialize() };
        }
    }
}
