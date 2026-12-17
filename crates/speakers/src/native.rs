//! The small part of the pinned Sherpa-ONNX C ABI used by the helper.

use libloading::Library;
#[cfg(windows)]
use sha2::{Digest, Sha256};
use sonafolio_speakers::{Runtime, SAMPLE_RATE, SpeakerSpan, TimeRange};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    io,
    marker::PhantomData,
    ops::Deref,
    path::Path,
    slice,
    sync::Mutex,
};
#[cfg(windows)]
use std::{
    fs::{self, File},
    io::Read,
};

pub(crate) const SHERPA_VERSION: &str = match option_env!("SONAFOLIO_SHERPA_VERSION") {
    Some(version) => version,
    None => "2.0.4",
};

// Field order follows sherpa-onnx/c-api/c-api.h at v2.0.4.
#[repr(C)]
struct PyannoteConfig {
    model: *const c_char,
    window_shift_ratio: f32,
}

#[repr(C)]
struct SegmentationConfig {
    pyannote: PyannoteConfig,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
}

#[repr(C)]
struct EmbeddingConfig {
    model: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
}

#[repr(C)]
struct ClusteringConfig {
    num_clusters: i32,
    threshold: f32,
    compute_confidence: i32,
}

#[repr(C)]
struct DiarizerConfig {
    segmentation: SegmentationConfig,
    embedding: EmbeddingConfig,
    clustering: ClusteringConfig,
    min_duration_on: f32,
    min_duration_off: f32,
}

#[repr(C)]
struct DiarizationSegment {
    start: f32,
    end: f32,
    speaker: i32,
    confidence: f32,
}

enum Diarizer {}
enum DiarizationResult {}
enum Embedder {}
enum AudioStream {}

type Destructor<T> = unsafe extern "C" fn(*const T);
type ProgressCallback = unsafe extern "C" fn(i32, i32, *mut c_void) -> i32;

struct NativeHandle<'a, T> {
    ptr: *const T,
    destroy: Destructor<T>,
    _library: PhantomData<&'a Library>,
}

impl<T> Drop for NativeHandle<'_, T> {
    fn drop(&mut self) {
        // The constructor checked the pointer and paired it with this library's destructor.
        unsafe { (self.destroy)(self.ptr) };
    }
}

pub struct SpeakerEngine {
    api: LoadedLibrary,
    embedding_provider: CString,
    segmentation_provider: CString,
    segmentation: CString,
    embedding: CString,
}

pub struct EmbeddingExtractor<'a> {
    engine: &'a SpeakerEngine,
    extractor: NativeHandle<'a, Embedder>,
    dimension: usize,
}

impl SpeakerEngine {
    pub fn open(
        runtime: &Runtime,
        embedding_provider: CString,
        segmentation_provider: CString,
    ) -> io::Result<Self> {
        let api = load_library(&runtime.library)?;
        // Call only the stable version probe until the pinned ABI is confirmed.
        let version = unsafe {
            let version = api
                .get::<unsafe extern "C" fn() -> *const c_char>(b"SherpaOnnxGetVersionStr")
                .map_err(io::Error::other)?;
            let pointer = version();
            (!pointer.is_null()).then(|| CStr::from_ptr(pointer))
        };
        if version.map(CStr::to_bytes) != Some(SHERPA_VERSION.as_bytes()) {
            return Err(io::Error::other(
                "The installed Sherpa-ONNX ABI is not supported.",
            ));
        }
        Ok(Self {
            api,
            embedding_provider,
            segmentation_provider,
            segmentation: model_path(&runtime.segmentation)?,
            embedding: model_path(&runtime.embedding)?,
        })
    }

    pub fn probe(&self) -> io::Result<()> {
        let _diarizer = self.diarizer()?;
        let _extractor = self.extractor()?;
        Ok(())
    }

    fn embedding_config(&self) -> EmbeddingConfig {
        EmbeddingConfig {
            model: self.embedding.as_ptr(),
            num_threads: 1,
            debug: 0,
            provider: self.embedding_provider.as_ptr(),
        }
    }

    fn diarizer(&self) -> io::Result<NativeHandle<'_, Diarizer>> {
        let config = DiarizerConfig {
            segmentation: SegmentationConfig {
                pyannote: PyannoteConfig {
                    model: self.segmentation.as_ptr(),
                    window_shift_ratio: 0.1,
                },
                num_threads: 2,
                debug: 0,
                provider: self.segmentation_provider.as_ptr(),
            },
            embedding: self.embedding_config(),
            // Harvest boundaries for clustering over duration-weighted CAM++ vectors.
            clustering: ClusteringConfig {
                num_clusters: -1,
                threshold: 0.05,
                compute_confidence: 0,
            },
            min_duration_on: 0.3,
            min_duration_off: 0.5,
        };
        // The config and its borrowed C strings survive the synchronous constructor call.
        unsafe {
            let create = self
                .symbol::<unsafe extern "C" fn(*const DiarizerConfig) -> *const Diarizer>(
                    b"SherpaOnnxCreateOfflineSpeakerDiarization",
                )?;
            let destroy = self.symbol(b"SherpaOnnxDestroyOfflineSpeakerDiarization")?;
            let rate = self.symbol::<unsafe extern "C" fn(*const Diarizer) -> i32>(
                b"SherpaOnnxOfflineSpeakerDiarizationGetSampleRate",
            )?;
            let diarizer = self.handle(create(&config), destroy, "speaker segmentation")?;
            if rate(diarizer.ptr) != SAMPLE_RATE as i32 {
                return Err(io::Error::other(
                    "The speaker segmentation sample rate is unsupported.",
                ));
            }
            Ok(diarizer)
        }
    }

    pub fn harvest(
        &self,
        samples: &[f32],
        progress: &mut (dyn FnMut(u8) + Send),
    ) -> io::Result<Vec<SpeakerSpan>> {
        let diarizer = self.diarizer()?;
        let length = i32::try_from(samples.len()).map_err(|_| {
            io::Error::other("The retained audio is too long for speaker analysis.")
        })?;
        // The progress context and samples remain live for the complete C API call.
        let progress = Mutex::new(progress);
        unsafe {
            let process = self.symbol::<unsafe extern "C" fn(
                *const Diarizer,
                *const f32,
                i32,
                ProgressCallback,
                *mut c_void,
            ) -> *const DiarizationResult>(
                b"SherpaOnnxOfflineSpeakerDiarizationProcessWithCallback",
            )?;
            let destroy = self.symbol(b"SherpaOnnxOfflineSpeakerDiarizationDestroyResult")?;
            let count = self.symbol::<unsafe extern "C" fn(*const DiarizationResult) -> i32>(
                b"SherpaOnnxOfflineSpeakerDiarizationResultGetNumSegments",
            )?;
            let sort = self.symbol::<unsafe extern "C" fn(
                *const DiarizationResult,
            ) -> *const DiarizationSegment>(
                b"SherpaOnnxOfflineSpeakerDiarizationResultSortByStartTime",
            )?;
            let destroy_segments =
                self.symbol(b"SherpaOnnxOfflineSpeakerDiarizationDestroySegment")?;
            let user_data = std::ptr::from_ref(&progress).cast_mut().cast();
            let result = self.handle(
                process(
                    diarizer.ptr,
                    samples.as_ptr(),
                    length,
                    report_progress,
                    user_data,
                ),
                destroy,
                "speaker analysis",
            )?;
            let count = usize::try_from(count(result.ptr))
                .ok()
                .filter(|count| *count <= 250_000)
                .ok_or_else(|| io::Error::other("Invalid speaker segmentation result size."))?;
            if count == 0 {
                return Ok(Vec::new());
            }
            let segments = self.handle(sort(result.ptr), destroy_segments, "speaker spans")?;
            let duration = samples.len() as u64 * 1000 / u64::from(SAMPLE_RATE);
            let mut ranges: Vec<_> = slice::from_raw_parts(segments.ptr, count)
                .iter()
                .filter_map(|segment| {
                    let range = to_range(segment, duration)?;
                    Some(u32::try_from(segment.speaker).map(|cluster| SpeakerSpan {
                        start_ms: range.start_ms,
                        end_ms: range.end_ms,
                        cluster,
                    }))
                })
                .collect::<Result<_, _>>()
                .map_err(|_| io::Error::other("Invalid speaker segmentation label."))?;
            ranges.sort_by_key(|range| (range.start_ms, range.end_ms, range.cluster));
            ranges.dedup();
            Ok(ranges)
        }
    }

    pub fn extractor(&self) -> io::Result<EmbeddingExtractor<'_>> {
        // The result and dimension belong to this version's extractor API.
        unsafe {
            let create = self
                .symbol::<unsafe extern "C" fn(*const EmbeddingConfig) -> *const Embedder>(
                    b"SherpaOnnxCreateSpeakerEmbeddingExtractor",
                )?;
            let destroy = self.symbol(b"SherpaOnnxDestroySpeakerEmbeddingExtractor")?;
            let dimension = self.symbol::<unsafe extern "C" fn(*const Embedder) -> i32>(
                b"SherpaOnnxSpeakerEmbeddingExtractorDim",
            )?;
            let extractor = self.handle(
                create(&self.embedding_config()),
                destroy,
                "voice embedding model",
            )?;
            let dimension = usize::try_from(dimension(extractor.ptr))
                .ok()
                .filter(|dimension| (1..=4096).contains(dimension))
                .ok_or_else(|| io::Error::other("Invalid speaker embedding dimension."))?;
            Ok(EmbeddingExtractor {
                engine: self,
                extractor,
                dimension,
            })
        }
    }

    /// The caller checks that the function signature matches the pinned C header.
    unsafe fn symbol<T: Copy>(&self, name: &[u8]) -> io::Result<T> {
        unsafe { self.api.get::<T>(name) }
            .map(|symbol| *symbol)
            .map_err(io::Error::other)
    }

    /// The caller supplies a matching pointer and destructor from this library.
    unsafe fn handle<T>(
        &self,
        ptr: *const T,
        destroy: Destructor<T>,
        operation: &str,
    ) -> io::Result<NativeHandle<'_, T>> {
        if ptr.is_null() {
            return Err(io::Error::other(format!(
                "Sherpa-ONNX could not complete {operation}."
            )));
        }
        Ok(NativeHandle {
            ptr,
            destroy,
            _library: PhantomData,
        })
    }
}

impl EmbeddingExtractor<'_> {
    pub fn embed(&self, samples: &[f32]) -> io::Result<Vec<f32>> {
        if samples.is_empty() {
            return Ok(Vec::new());
        }
        let length = i32::try_from(samples.len()).map_err(io::Error::other)?;
        // The stream and embedding are allocated and destroyed by the pinned ABI.
        // The samples remain valid throughout the synchronous embedding calculation.
        unsafe {
            let create = self
                .engine
                .symbol::<unsafe extern "C" fn(*const Embedder) -> *const AudioStream>(
                    b"SherpaOnnxSpeakerEmbeddingExtractorCreateStream",
                )?;
            let destroy = self.engine.symbol(b"SherpaOnnxDestroyOnlineStream")?;
            let accept =
                self.engine
                    .symbol::<unsafe extern "C" fn(*const AudioStream, i32, *const f32, i32)>(
                        b"SherpaOnnxOnlineStreamAcceptWaveform",
                    )?;
            let finish = self
                .engine
                .symbol::<unsafe extern "C" fn(*const AudioStream)>(
                    b"SherpaOnnxOnlineStreamInputFinished",
                )?;
            let ready =
                self.engine
                    .symbol::<unsafe extern "C" fn(*const Embedder, *const AudioStream) -> i32>(
                        b"SherpaOnnxSpeakerEmbeddingExtractorIsReady",
                    )?;
            let compute = self.engine.symbol::<unsafe extern "C" fn(
                *const Embedder,
                *const AudioStream,
            ) -> *const f32>(
                b"SherpaOnnxSpeakerEmbeddingExtractorComputeEmbedding"
            )?;
            let free = self
                .engine
                .symbol(b"SherpaOnnxSpeakerEmbeddingExtractorDestroyEmbedding")?;
            let stream =
                self.engine
                    .handle(create(self.extractor.ptr), destroy, "voice sample stream")?;
            accept(stream.ptr, SAMPLE_RATE as i32, samples.as_ptr(), length);
            finish(stream.ptr);
            if ready(self.extractor.ptr, stream.ptr) == 0 {
                return Ok(Vec::new());
            }
            let embedding = self.engine.handle(
                compute(self.extractor.ptr, stream.ptr),
                free,
                "voice embedding",
            )?;
            let vector = slice::from_raw_parts(embedding.ptr, self.dimension);
            if vector.iter().any(|value| !value.is_finite()) {
                return Err(io::Error::other(
                    "The voice model produced a non-finite embedding.",
                ));
            }
            Ok(vector.to_vec())
        }
    }
}

unsafe extern "C" fn report_progress(processed: i32, total: i32, data: *mut c_void) -> i32 {
    if total > 0 {
        // harvest() passes a live reference and the C API does not retain it.
        let report = unsafe { &*data.cast::<Mutex<&mut (dyn FnMut(u8) + Send)>>() };
        let done = i64::from(processed.clamp(0, total));
        if let Ok(mut report) = report.lock() {
            report((done * 100 / i64::from(total)) as u8);
        }
    }
    0
}

fn to_range(segment: &DiarizationSegment, duration: u64) -> Option<TimeRange> {
    if !segment.start.is_finite() || !segment.end.is_finite() {
        return None;
    }
    let ms = |seconds: f32| ((f64::from(seconds) * 1000.0).round() as u64).min(duration);
    let start_ms = ms(segment.start);
    let end_ms = ms(segment.end);
    (start_ms < end_ms).then_some(TimeRange { start_ms, end_ms })
}

pub(crate) fn model_path(path: &Path) -> io::Result<CString> {
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes()
    };
    #[cfg(not(unix))]
    let bytes = path
        .to_str()
        .ok_or_else(|| io::Error::other("A model path contains invalid Unicode."))?
        .as_bytes();
    CString::new(bytes).map_err(io::Error::other)
}

pub(crate) struct LoadedLibrary {
    // Drop the Sherpa library before its runtime dependencies.
    api: Library,
    #[cfg(windows)]
    _onnxruntime: Library,
    #[cfg(windows)]
    _onnxruntime_providers_shared: Library,
}

impl Deref for LoadedLibrary {
    type Target = Library;

    fn deref(&self) -> &Self::Target {
        &self.api
    }
}

#[cfg(windows)]
const WINDOWS_ONNXRUNTIME_SHA256: &str = match option_env!("SONAFOLIO_SHERPA_ORT_SHA256") {
    Some(digest) => digest,
    None if cfg!(target_arch = "aarch64") => {
        "968d081836cad9af537105f59e34d4997bca2ce6d78ff39d3e47660620e8a642"
    }
    None => "7f66f939a881baf4f46a2216496798edf4a1429878b646d12674aa62f27d8a25",
};
#[cfg(windows)]
const WINDOWS_ONNXRUNTIME_PROVIDERS_SHA256: &str =
    match option_env!("SONAFOLIO_SHERPA_ORT_SHARED_SHA256") {
        Some(digest) => digest,
        None if cfg!(target_arch = "aarch64") => {
            "05fb0cc694b0671db544e77c55c3736d13be850b8b4045145e982e072e6f938f"
        }
        None => "551d0e1fe4c227d8542314ba718d52f4379e0c7bfe729a37c59833a884e27b4d",
    };

pub(crate) fn load_library(path: &Path) -> io::Result<LoadedLibrary> {
    // The parent provides an absolute local runtime path. Inference and native loading are
    // confined to this helper, so a failed load or model cannot terminate the desktop.
    #[cfg(windows)]
    let result = unsafe {
        use libloading::os::windows::{
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
            Library as WindowsLibrary,
        };

        let directory = path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "The Sherpa runtime has no directory.",
            )
        })?;
        let providers_path = directory.join("onnxruntime_providers_shared.dll");
        let onnxruntime_path = directory.join("onnxruntime.dll");
        verify_pinned_file(&providers_path, WINDOWS_ONNXRUNTIME_PROVIDERS_SHA256)?;
        verify_pinned_file(&onnxruntime_path, WINDOWS_ONNXRUNTIME_SHA256)?;

        // Windows may reuse a same-named DLL that was loaded from System32, even when
        // Sherpa itself is loaded by absolute path. Load and retain the verified package
        // dependencies first so Sherpa's import resolves to the adjacent pinned runtime.
        let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;
        let onnxruntime_providers_shared = WindowsLibrary::load_with_flags(&providers_path, flags)
            .map(Library::from)
            .map_err(io::Error::other)?;
        let onnxruntime = WindowsLibrary::load_with_flags(&onnxruntime_path, flags)
            .map(Library::from)
            .map_err(io::Error::other)?;
        let api = WindowsLibrary::load_with_flags(path, flags)
            .map(Library::from)
            .map_err(io::Error::other)?;
        verify_loaded_module_path("onnxruntime.dll", &onnxruntime_path)?;
        verify_loaded_module_path("onnxruntime_providers_shared.dll", &providers_path)?;
        Ok(LoadedLibrary {
            api,
            _onnxruntime: onnxruntime,
            _onnxruntime_providers_shared: onnxruntime_providers_shared,
        })
    };
    #[cfg(not(windows))]
    let result = unsafe { Library::new(path) }
        .map(|api| LoadedLibrary { api })
        .map_err(io::Error::other);
    result
}

#[cfg(windows)]
fn verify_pinned_file(path: &Path, expected_sha256: &str) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A speaker runtime DLL path is not absolute.",
        ));
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "A speaker runtime DLL is not a regular file.",
        ));
    }
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0; 128 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let actual = hex::encode(hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "A packaged speaker runtime DLL failed its integrity check.",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn verify_loaded_module_path(name: &str, expected: &Path) -> io::Result<()> {
    use std::{ffi::c_void, os::windows::ffi::OsStringExt, path::PathBuf};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
        fn GetModuleFileNameW(module: *mut c_void, filename: *mut u16, size: u32) -> u32;
    }

    let mut wide_name: Vec<u16> = name.encode_utf16().collect();
    wide_name.push(0);
    let module = unsafe { GetModuleHandleW(wide_name.as_ptr()) };
    if module.is_null() {
        return Err(io::Error::other(
            "A packaged speaker runtime DLL is not loaded.",
        ));
    }
    let mut buffer = vec![0; 32_768];
    let length =
        unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(io::Error::other(
            "Could not identify the loaded speaker runtime DLL.",
        ));
    }
    let loaded = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length]));
    let loaded = fs::canonicalize(loaded)?;
    let expected = fs::canonicalize(expected)?;
    if !loaded
        .to_string_lossy()
        .eq_ignore_ascii_case(&expected.to_string_lossy())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Windows loaded a speaker runtime DLL from outside the packaged runtime.",
        ));
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn speaker_runtime_probe_uses_its_pinned_onnxruntime() {
        let Ok(directory) = std::env::var("SONAFOLIO_TEST_SPEAKERS_RUNTIME") else {
            eprintln!("Skipping packaged Windows speaker probe; no runtime path was supplied.");
            return;
        };
        let runtime = Runtime::from_directory(Path::new(&directory)).unwrap();
        let engine = SpeakerEngine::open(&runtime, c"cpu".into(), c"cpu".into()).unwrap();
        engine.probe().unwrap();

        let directory = runtime.library.parent().unwrap();
        verify_loaded_module_path("onnxruntime.dll", &directory.join("onnxruntime.dll")).unwrap();
        verify_loaded_module_path(
            "onnxruntime_providers_shared.dll",
            &directory.join("onnxruntime_providers_shared.dll"),
        )
        .unwrap();
    }
}
