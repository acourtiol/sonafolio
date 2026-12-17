//! Isolated CPU transcription mode using Sherpa-ONNX's pinned v2.0.4 C API.

use crate::native::{LoadedLibrary, SHERPA_VERSION, load_library, model_path};
use libloading::Library;
use serde_json::json;
use std::{
    ffi::{CStr, CString, c_char},
    io::{self, Read, Write},
    marker::PhantomData,
    mem::size_of,
    path::Path,
    slice,
};

const SAMPLE_RATE: i32 = 16_000;
const MAX_SAMPLES: usize = 960_000;
const MAX_FRAME_BYTES: usize = 1024 * 1024;
// JSON may escape each control byte as six ASCII bytes. Keep transcripts small
// enough that the framed JSON response always fits the 1 MiB protocol ceiling.
const MAX_TEXT_BYTES: usize = MAX_FRAME_BYTES / 6 - 128;
const MODEL_ID: &str = "parakeet-tdt-0.6b-v3";

#[cfg(not(target_pointer_width = "64"))]
compile_error!("the pinned Sherpa-ONNX Parakeet ABI requires 64-bit targets");

#[repr(C)]
struct FeatureConfig {
    sample_rate: i32,
    feature_dim: i32,
}

#[repr(C)]
struct OfflineTransducerModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    joiner: *const c_char,
}

#[repr(C)]
#[allow(dead_code)]
struct OfflineWhisperModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    language: *const c_char,
    task: *const c_char,
    tail_paddings: i32,
    enable_token_timestamps: i32,
    enable_segment_timestamps: i32,
}

// The pinned v2.0.4 header has additional model-family fields after
// model_type. They are unused by Parakeet, so retain that ABI tail as named
// zero-filled storage while keeping every field we set strongly typed.
#[repr(C)]
#[allow(dead_code)]
struct OfflineModelConfig {
    transducer: OfflineTransducerModelConfig,
    paraformer: *const c_char,
    nemo_ctc: *const c_char,
    whisper: OfflineWhisperModelConfig,
    tdnn: *const c_char,
    tokens: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
    model_type: *const c_char,
    unused_model_families: [u64; 49],
}

#[repr(C)]
struct OfflineLmConfig {
    model: *const c_char,
    scale: f32,
}

#[repr(C)]
struct HomophoneReplacerConfig {
    dict_dir: *const c_char,
    lexicon: *const c_char,
    rule_fsts: *const c_char,
}

#[repr(C)]
struct OfflineCtcFstDecoderConfig {
    graph: *const c_char,
    max_active: i32,
}

#[repr(C)]
struct OfflineRecognizerConfig {
    feature: FeatureConfig,
    model: OfflineModelConfig,
    lm: OfflineLmConfig,
    decoding_method: *const c_char,
    max_active_paths: i32,
    hotwords_file: *const c_char,
    hotwords_score: f32,
    rule_fsts: *const c_char,
    rule_fars: *const c_char,
    blank_penalty: f32,
    homophone: HomophoneReplacerConfig,
    ctc_fst: OfflineCtcFstDecoderConfig,
}

enum OfflineRecognizer {}
enum OfflineStream {}
enum OfflineRecognizerResult {}

type Destructor<T> = unsafe extern "C" fn(*const T);

struct NativeHandle<'a, T> {
    ptr: *const T,
    destroy: Destructor<T>,
    _library: PhantomData<&'a Library>,
}

impl<T> Drop for NativeHandle<'_, T> {
    fn drop(&mut self) {
        // Each handle is paired with its destructor from the same loaded ABI.
        unsafe { (self.destroy)(self.ptr) };
    }
}

pub(crate) struct ParakeetEngine {
    api: LoadedLibrary,
    recognizer: *const OfflineRecognizer,
    destroy_recognizer: Destructor<OfflineRecognizer>,
    _paths: [CString; 4],
}

impl ParakeetEngine {
    pub(crate) fn open(
        runtime_directory: &Path,
        model_directory: &Path,
        threads: i32,
    ) -> io::Result<Self> {
        #[cfg(not(target_pointer_width = "64"))]
        return Err(io::Error::other(
            "The Parakeet helper requires a 64-bit Sherpa-ONNX runtime.",
        ));

        if !runtime_directory.is_absolute() || !model_directory.is_absolute() {
            return Err(io::Error::other("Parakeet paths must be absolute."));
        }
        if !(1..=64).contains(&threads) {
            return Err(io::Error::other("The Parakeet thread count is invalid."));
        }

        let paths = [
            model_path(&required_file(model_directory, "encoder.int8.onnx")?)?,
            model_path(&required_file(model_directory, "decoder.int8.onnx")?)?,
            model_path(&required_file(model_directory, "joiner.int8.onnx")?)?,
            model_path(&required_file(model_directory, "tokens.txt")?)?,
        ];
        let library_path = super::Runtime::native_library(runtime_directory);
        if !library_path.is_absolute() || !library_path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "The Sherpa-ONNX native runtime is missing.",
            ));
        }
        let api = load_library(&library_path)?;
        let version = unsafe {
            let get_version = symbol::<unsafe extern "C" fn() -> *const c_char>(
                &api,
                b"SherpaOnnxGetVersionStr",
            )?;
            let version = get_version();
            (!version.is_null()).then(|| CStr::from_ptr(version))
        };
        if version.map(CStr::to_bytes) != Some(SHERPA_VERSION.as_bytes()) {
            return Err(io::Error::other(
                "The installed Sherpa-ONNX ABI is not supported.",
            ));
        }
        let create = unsafe {
            symbol::<
                unsafe extern "C" fn(*const OfflineRecognizerConfig) -> *const OfflineRecognizer,
            >(&api, b"SherpaOnnxCreateOfflineRecognizer")?
        };
        let destroy_recognizer = unsafe {
            symbol::<Destructor<OfflineRecognizer>>(&api, b"SherpaOnnxDestroyOfflineRecognizer")?
        };

        let config = recognizer_config(&paths, threads);
        let recognizer = unsafe { create(&config) };
        if recognizer.is_null() {
            return Err(io::Error::other(
                "Sherpa-ONNX could not load the Parakeet model.",
            ));
        }

        Ok(Self {
            api,
            recognizer,
            destroy_recognizer,
            _paths: paths,
        })
    }

    pub(crate) fn transcribe(&self, samples: &[f32]) -> io::Result<String> {
        if samples.is_empty() || samples.len() > MAX_SAMPLES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Audio chunk length is out of range.",
            ));
        }
        if samples
            .iter()
            .any(|sample| !sample.is_finite() || !(-1.0..=1.0).contains(sample))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Audio samples must be finite normalized mono PCM.",
            ));
        }

        // The stream and result objects remain tied to this engine, keeping the
        // Sherpa library loaded until their matching destructors have run.
        unsafe {
            let create_stream = symbol::<
                unsafe extern "C" fn(*const OfflineRecognizer) -> *const OfflineStream,
            >(&self.api, b"SherpaOnnxCreateOfflineStream")?;
            let destroy_stream =
                symbol::<Destructor<OfflineStream>>(&self.api, b"SherpaOnnxDestroyOfflineStream")?;
            let accept = symbol::<unsafe extern "C" fn(*const OfflineStream, i32, *const f32, i32)>(
                &self.api,
                b"SherpaOnnxAcceptWaveformOffline",
            )?;
            let decode = symbol::<
                unsafe extern "C" fn(*const OfflineRecognizer, *const OfflineStream),
            >(&self.api, b"SherpaOnnxDecodeOfflineStream")?;
            let get_result = symbol::<
                unsafe extern "C" fn(*const OfflineStream) -> *const OfflineRecognizerResult,
            >(&self.api, b"SherpaOnnxGetOfflineStreamResult")?;
            let destroy_result = symbol::<Destructor<OfflineRecognizerResult>>(
                &self.api,
                b"SherpaOnnxDestroyOfflineRecognizerResult",
            )?;

            let stream = self.handle(
                create_stream(self.recognizer),
                destroy_stream,
                "offline audio stream",
            )?;
            let sample_count = i32::try_from(samples.len()).map_err(io::Error::other)?;
            accept(stream.ptr, SAMPLE_RATE, samples.as_ptr(), sample_count);
            decode(self.recognizer, stream.ptr);
            let result = self.handle(
                get_result(stream.ptr),
                destroy_result,
                "transcription result",
            )?;
            result_text(result.ptr)
        }
    }

    unsafe fn handle<'a, T>(
        &'a self,
        ptr: *const T,
        destroy: Destructor<T>,
        operation: &str,
    ) -> io::Result<NativeHandle<'a, T>> {
        if ptr.is_null() {
            return Err(io::Error::other(format!(
                "Sherpa-ONNX could not create {operation}."
            )));
        }
        Ok(NativeHandle {
            ptr,
            destroy,
            _library: PhantomData,
        })
    }
}

impl Drop for ParakeetEngine {
    fn drop(&mut self) {
        // Destroy the recognizer before `api` is dropped.
        unsafe { (self.destroy_recognizer)(self.recognizer) };
    }
}

pub(crate) fn run_protocol(
    runtime_directory: &Path,
    model_directory: &Path,
    threads: i32,
) -> io::Result<()> {
    let engine = match ParakeetEngine::open(runtime_directory, model_directory, threads) {
        Ok(engine) => engine,
        Err(error) => {
            let _ = write_frame(
                &mut io::stdout().lock(),
                &json!({"error":bounded_error(&error)}),
            );
            return Err(error);
        }
    };

    let mut stdout = io::stdout().lock();
    write_frame(
        &mut stdout,
        &json!({"ready":true,"backend":"cpu","model":MODEL_ID}),
    )?;

    let mut stdin = io::stdin().lock();
    loop {
        let samples = match read_chunk(&mut stdin) {
            Ok(Some(samples)) => samples,
            Ok(None) => return Ok(()),
            Err(error) => {
                write_frame(&mut stdout, &json!({"error":bounded_error(&error)}))?;
                return Err(error);
            }
        };
        match engine.transcribe(&samples) {
            Ok(text) => write_text_frame(&mut stdout, &text)?,
            Err(error) => write_frame(&mut stdout, &json!({"error":bounded_error(&error)}))?,
        }
    }
}

fn read_chunk(reader: &mut impl Read) -> io::Result<Option<Vec<f32>>> {
    let mut header = [0u8; 4];
    if reader.read(&mut header[..1])? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut header[1..])?;
    let count = u32::from_le_bytes(header) as usize;
    if count == 0 || count > MAX_SAMPLES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The Parakeet sample count is out of range.",
        ));
    }
    let byte_count = count
        .checked_mul(size_of::<f32>())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Frame size overflow."))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(byte_count)
        .map_err(io::Error::other)?;
    bytes.resize(byte_count, 0);
    reader.read_exact(&mut bytes)?;
    let mut samples = Vec::new();
    samples.try_reserve_exact(count).map_err(io::Error::other)?;
    let (sample_bytes, remainder) = bytes.as_chunks::<4>();
    debug_assert!(remainder.is_empty());
    for sample in sample_bytes {
        let sample = f32::from_le_bytes(*sample);
        if !sample.is_finite() || !(-1.0..=1.0).contains(&sample) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The Parakeet audio frame has invalid samples.",
            ));
        }
        samples.push(sample);
    }
    Ok(Some(samples))
}

fn write_frame(writer: &mut impl Write, value: &serde_json::Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    if bytes.len() > MAX_FRAME_BYTES || bytes.len() > u32::MAX as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The Parakeet response exceeds the protocol limit.",
        ));
    }
    writer.write_all(&(bytes.len() as u32).to_le_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}

fn bounded_error(error: &dyn std::fmt::Display) -> String {
    let mut message = error.to_string();
    if message.len() > 4096 {
        let mut end = 4096;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
    }
    message
}

fn write_text_frame(writer: &mut impl Write, text: &str) -> io::Result<()> {
    let response = json!({"text":text,"backend":"cpu"});
    match write_frame(writer, &response) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => write_frame(
            writer,
            &json!({"error":"Parakeet transcription exceeded the response limit."}),
        ),
        Err(error) => Err(error),
    }
}

fn result_text(result: *const OfflineRecognizerResult) -> io::Result<String> {
    // The pinned C result begins with a null-terminated UTF-8 `text` field.
    let text = unsafe { result.cast::<*const c_char>().read() };
    if text.is_null() {
        return Err(io::Error::other("Sherpa-ONNX returned no transcript."));
    }
    let mut len = 0usize;
    while len <= MAX_TEXT_BYTES {
        if unsafe { text.add(len).read() } == 0 {
            let bytes = unsafe { slice::from_raw_parts(text.cast::<u8>(), len) };
            return std::str::from_utf8(bytes)
                .map(str::to_owned)
                .map_err(io::Error::other);
        }
        len += 1;
    }
    Err(io::Error::other(
        "Sherpa-ONNX transcript exceeded the limit.",
    ))
}

fn required_file(directory: &Path, name: &str) -> io::Result<std::path::PathBuf> {
    let path = directory.join(name);
    if !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("The Parakeet model file {name} is missing."),
        ));
    }
    Ok(path)
}

unsafe fn symbol<T: Copy>(library: &Library, name: &[u8]) -> io::Result<T> {
    unsafe { library.get::<T>(name) }
        .map(|symbol| *symbol)
        .map_err(io::Error::other)
}

fn recognizer_config(paths: &[CString; 4], threads: i32) -> OfflineRecognizerConfig {
    OfflineRecognizerConfig {
        feature: FeatureConfig {
            sample_rate: SAMPLE_RATE,
            feature_dim: 80,
        },
        model: OfflineModelConfig {
            transducer: OfflineTransducerModelConfig {
                encoder: paths[0].as_ptr(),
                decoder: paths[1].as_ptr(),
                joiner: paths[2].as_ptr(),
            },
            paraformer: std::ptr::null(),
            nemo_ctc: std::ptr::null(),
            whisper: OfflineWhisperModelConfig {
                encoder: std::ptr::null(),
                decoder: std::ptr::null(),
                language: std::ptr::null(),
                task: std::ptr::null(),
                tail_paddings: 0,
                enable_token_timestamps: 0,
                enable_segment_timestamps: 0,
            },
            tdnn: std::ptr::null(),
            tokens: paths[3].as_ptr(),
            num_threads: threads,
            debug: 0,
            provider: c"cpu".as_ptr(),
            model_type: c"nemo_transducer".as_ptr(),
            unused_model_families: [0; 49],
        },
        lm: OfflineLmConfig {
            model: std::ptr::null(),
            scale: 0.0,
        },
        decoding_method: c"greedy_search".as_ptr(),
        max_active_paths: 4,
        hotwords_file: std::ptr::null(),
        hotwords_score: 0.0,
        rule_fsts: std::ptr::null(),
        rule_fars: std::ptr::null(),
        blank_penalty: 0.0,
        homophone: HomophoneReplacerConfig {
            dict_dir: std::ptr::null(),
            lexicon: std::ptr::null(),
            rule_fsts: std::ptr::null(),
        },
        ctc_fst: OfflineCtcFstDecoderConfig {
            graph: std::ptr::null(),
            max_active: 0,
        },
    }
}

const _: [(); 120] = [(); std::mem::offset_of!(OfflineModelConfig, model_type)];
const _: [(); 528] = [(); std::mem::offset_of!(OfflineRecognizerConfig, lm)];
const _: [(); 520] = [(); size_of::<OfflineModelConfig>()];
const _: [(); 640] = [(); size_of::<OfflineRecognizerConfig>()];
const _: [(); 24] = [(); size_of::<OfflineTransducerModelConfig>()];
const _: [(); 48] = [(); size_of::<OfflineWhisperModelConfig>()];
const _: [(); 16] = [(); size_of::<OfflineLmConfig>()];
const _: [(); 24] = [(); size_of::<HomophoneReplacerConfig>()];
const _: [(); 16] = [(); size_of::<OfflineCtcFstDecoderConfig>()];

#[cfg(test)]
mod tests {
    use super::{
        MAX_FRAME_BYTES, MAX_SAMPLES, MAX_TEXT_BYTES, read_chunk, recognizer_config,
        write_text_frame,
    };
    use std::ffi::CString;
    use std::io::Cursor;

    #[test]
    fn reads_little_endian_float_frames_and_clean_eof() {
        let mut frame = 2u32.to_le_bytes().to_vec();
        frame.extend_from_slice(&0.25f32.to_le_bytes());
        frame.extend_from_slice(&(-0.5f32).to_le_bytes());
        assert_eq!(
            read_chunk(&mut Cursor::new(frame)).unwrap(),
            Some(vec![0.25, -0.5])
        );
        assert_eq!(
            read_chunk(&mut Cursor::new(Vec::<u8>::new())).unwrap(),
            None
        );
    }

    #[test]
    fn rejects_bad_counts_samples_and_truncated_frames() {
        assert!(read_chunk(&mut Cursor::new(0u32.to_le_bytes())).is_err());
        assert!(read_chunk(&mut Cursor::new(((MAX_SAMPLES + 1) as u32).to_le_bytes())).is_err());
        let mut nan = 1u32.to_le_bytes().to_vec();
        nan.extend_from_slice(&f32::NAN.to_le_bytes());
        assert!(read_chunk(&mut Cursor::new(nan)).is_err());
        let mut truncated = 2u32.to_le_bytes().to_vec();
        truncated.extend_from_slice(&0.0f32.to_le_bytes());
        assert!(read_chunk(&mut Cursor::new(truncated)).is_err());
    }

    #[test]
    fn text_response_remains_within_the_frame_limit_after_json_escaping() {
        let text = "\n".repeat(MAX_TEXT_BYTES);
        let mut frame = Vec::new();
        write_text_frame(&mut frame, &text).unwrap();
        let length = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
        assert!(length <= MAX_FRAME_BYTES);
        assert_eq!(frame.len(), length + 4);
    }

    #[test]
    fn config_uses_cpu_nemo_transducer_without_language_injection() {
        let paths = [
            CString::new("encoder").unwrap(),
            CString::new("decoder").unwrap(),
            CString::new("joiner").unwrap(),
            CString::new("tokens").unwrap(),
        ];
        let config = recognizer_config(&paths, 3);
        assert_eq!(
            std::mem::offset_of!(super::OfflineRecognizerConfig, model),
            8
        );
        assert_eq!(
            std::mem::offset_of!(super::OfflineRecognizerConfig, lm),
            528
        );
        assert_eq!(
            std::mem::offset_of!(super::OfflineRecognizerConfig, decoding_method),
            544
        );
        assert_eq!(
            std::mem::offset_of!(super::OfflineRecognizerConfig, homophone),
            600
        );
        assert_eq!(
            std::mem::offset_of!(super::OfflineRecognizerConfig, ctc_fst),
            624
        );
        assert_eq!(
            std::mem::offset_of!(super::OfflineModelConfig, transducer),
            0
        );
        assert_eq!(std::mem::offset_of!(super::OfflineModelConfig, whisper), 40);
        assert_eq!(std::mem::offset_of!(super::OfflineModelConfig, tokens), 96);
        assert_eq!(
            std::mem::offset_of!(super::OfflineModelConfig, num_threads),
            104
        );
        assert_eq!(
            std::mem::offset_of!(super::OfflineModelConfig, provider),
            112
        );
        assert_eq!(
            std::mem::offset_of!(super::OfflineModelConfig, model_type),
            120
        );
        assert_eq!(config.feature.sample_rate, 16_000);
        assert_eq!(config.feature.feature_dim, 80);
        assert_eq!(config.model.transducer.encoder, paths[0].as_ptr());
        assert_eq!(config.model.transducer.decoder, paths[1].as_ptr());
        assert_eq!(config.model.transducer.joiner, paths[2].as_ptr());
        assert_eq!(config.model.tokens, paths[3].as_ptr());
        assert_eq!(config.model.num_threads, 3);
        // The C string value is the contract. Separate translation units may store identical literals at different addresses.
        assert_eq!(
            unsafe { std::ffi::CStr::from_ptr(config.model.provider) },
            c"cpu"
        );
        assert_eq!(
            unsafe { std::ffi::CStr::from_ptr(config.model.model_type) },
            c"nemo_transducer"
        );
        assert!(config.model.whisper.language.is_null());
    }
}
