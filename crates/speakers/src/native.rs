//! The small part of the pinned Sherpa-ONNX C ABI used by the helper.

use libloading::Library;
use localscribe_speakers::{Runtime, SAMPLE_RATE, SpeakerSpan, TimeRange};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    io,
    marker::PhantomData,
    path::Path,
    slice,
    sync::Mutex,
};

const SHERPA_VERSION: &CStr = c"2.0.3";

// Field order follows sherpa-onnx/c-api/c-api.h at v2.0.3.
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
    api: Library,
    segmentation: CString,
    embedding: CString,
}

pub struct EmbeddingExtractor<'a> {
    engine: &'a SpeakerEngine,
    extractor: NativeHandle<'a, Embedder>,
    dimension: usize,
}

impl SpeakerEngine {
    pub fn open(runtime: &Runtime) -> io::Result<Self> {
        let api = load_library(&runtime.library)?;
        // Call only the stable version probe until the pinned ABI is confirmed.
        let version = unsafe {
            let version = api
                .get::<unsafe extern "C" fn() -> *const c_char>(b"SherpaOnnxGetVersionStr")
                .map_err(io::Error::other)?;
            let pointer = version();
            (!pointer.is_null()).then(|| CStr::from_ptr(pointer))
        };
        if version != Some(SHERPA_VERSION) {
            return Err(io::Error::other(
                "The installed Sherpa-ONNX ABI is not supported.",
            ));
        }
        Ok(Self {
            api,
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
            provider: c"cpu".as_ptr(),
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
                provider: c"cpu".as_ptr(),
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

pub(crate) fn load_library(path: &Path) -> io::Result<Library> {
    // The parent provides an absolute local runtime path. Inference and native loading are
    // confined to this helper, so a failed load or model cannot terminate the desktop.
    #[cfg(windows)]
    let result = unsafe {
        use libloading::os::windows::{
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
            Library as WindowsLibrary,
        };
        WindowsLibrary::load_with_flags(
            path,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
        .map(Library::from)
    };
    #[cfg(not(windows))]
    let result = unsafe { Library::new(path) };
    result.map_err(io::Error::other)
}
