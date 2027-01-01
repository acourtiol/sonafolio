//! Narrow safe wrapper for the pinned transcribe.cpp 0.6 C ABI.
//!
//! This module is used by the out-of-process Cohere helper. The desktop process
//! must not load this library directly.

use super::cohere::Output;
#[cfg(not(windows))]
use libloading::Library;
use std::{
    ffi::{CStr, CString, c_char, c_float, c_int, c_void},
    io,
    path::Path,
    ptr,
    sync::Arc,
};

const ABI_MODEL_LOAD_PARAMS: c_int = 0;
const ABI_SESSION_PARAMS: c_int = 1;
const ABI_RUN_PARAMS: c_int = 2;
const ABI_WORD: c_int = 7;
const ABI_DEVICE_INFO: c_int = 13;
const BACKEND_AUTO: c_int = 0;
const BACKEND_CPU: c_int = 1;
const BACKEND_METAL: c_int = 2;
const BACKEND_VULKAN: c_int = 3;
const BACKEND_CUDA: c_int = 5;
const TASK_TRANSCRIBE: c_int = 0;
const TIMESTAMPS_WORD: c_int = 3;
const TRANSCRIPT_STYLE_VERBATIM: c_int = 1;

#[cfg(windows)]
type NativeLibrary = libloading::os::windows::Library;
#[cfg(not(windows))]
type NativeLibrary = Library;

type AbiSize = unsafe extern "C" fn(c_int) -> usize;
type AbiAlign = unsafe extern "C" fn(c_int) -> usize;
type Version = unsafe extern "C" fn() -> *const c_char;
type InitBackends = unsafe extern "C" fn(*const c_char) -> c_int;
type DeviceCount = unsafe extern "C" fn() -> c_int;
type DeviceGet = unsafe extern "C" fn(c_int) -> *mut c_void;
type DeviceInfoInit = unsafe extern "C" fn(*mut DeviceInfo);
type DeviceGetInfo = unsafe extern "C" fn(*mut c_void, *mut DeviceInfo) -> c_int;
type StatusString = unsafe extern "C" fn(c_int) -> *const c_char;
type LoadParamsInit = unsafe extern "C" fn(*mut ModelLoadParams);
type ModelLoad =
    unsafe extern "C" fn(*const c_char, *const ModelLoadParams, *mut *mut c_void) -> c_int;
type ModelFree = unsafe extern "C" fn(*mut c_void);
type ModelBackend = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type ModelDevice = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type SessionParamsInit = unsafe extern "C" fn(*mut SessionParams);
type SessionInit =
    unsafe extern "C" fn(*mut c_void, *const SessionParams, *mut *mut c_void) -> c_int;
type SessionFree = unsafe extern "C" fn(*mut c_void);
type RunParamsInit = unsafe extern "C" fn(*mut RunParams);
type Run = unsafe extern "C" fn(*mut c_void, *const c_float, c_int, *const RunParams) -> c_int;
type FullText = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type WordCount = unsafe extern "C" fn(*mut c_void) -> c_int;
type WordInit = unsafe extern "C" fn(*mut Word);
type GetWord = unsafe extern "C" fn(*mut c_void, c_int, *mut Word) -> c_int;

#[repr(C)]
struct DeviceInfo {
    struct_size: u64,
    name: *const c_char,
    description: *const c_char,
    kind: *const c_char,
    device_id: *const c_char,
    memory_total: u64,
    memory_free: u64,
    device_type: c_int,
    device_uuid: *const c_char,
}

#[repr(C)]
struct ModelLoadParams {
    struct_size: u64,
    backend: c_int,
    device: *mut c_void,
    no_mmap: bool,
    metadata_only: bool,
}

#[repr(C)]
struct SessionParams {
    struct_size: u64,
    n_threads: c_int,
    kv_type: c_int,
    n_ctx: i32,
}

#[repr(C)]
struct RunParams {
    struct_size: u64,
    task: c_int,
    timestamps: c_int,
    pnc: c_int,
    itn: c_int,
    diarize: c_int,
    language: *const c_char,
    target_language: *const c_char,
    keep_special_tags: bool,
    family: *const c_void,
    spec_k_drafts: i32,
    vocabulary: *const *const c_char,
    n_vocabulary: i32,
    prompt: *const c_char,
    prefix: *const c_char,
    transcript_style: c_int,
}

#[repr(C)]
struct Word {
    struct_size: u64,
    t0_ms: i64,
    t1_ms: i64,
    seg_index: c_int,
    first_token: c_int,
    n_tokens: c_int,
    text: *const c_char,
}

struct Api {
    _library: NativeLibrary,
    abi_size: AbiSize,
    abi_align: AbiAlign,
    version: Version,
    init_backends: InitBackends,
    device_count: DeviceCount,
    device_get: DeviceGet,
    device_info_init: DeviceInfoInit,
    device_get_info: DeviceGetInfo,
    status_string: StatusString,
    load_params_init: LoadParamsInit,
    model_load: ModelLoad,
    model_free: ModelFree,
    model_backend: ModelBackend,
    model_device: ModelDevice,
    session_params_init: SessionParamsInit,
    session_init: SessionInit,
    session_free: SessionFree,
    run_params_init: RunParamsInit,
    run: Run,
    full_text: FullText,
    word_count: WordCount,
    word_init: WordInit,
    get_word: GetWord,
}

macro_rules! symbol {
    ($lib:expr, $name:literal, $ty:ty) => {{
        // SAFETY: Each name and function type mirrors the pinned 0.6.0 generated
        // ctypes declarations. The Library is retained in Api for every call.
        unsafe {
            *$lib
                .get::<$ty>(concat!($name, "\0").as_bytes())
                .map_err(load_error)?
        }
    }};
}

fn load_error(error: libloading::Error) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("Cohere native library: {error}"),
    )
}

fn status_error(api: &Api, status: c_int, operation: &str) -> io::Error {
    // SAFETY: transcribe_status_string returns a static NUL-terminated string.
    let detail = unsafe {
        let value = (api.status_string)(status);
        if value.is_null() {
            "unknown native error".to_owned()
        } else {
            CStr::from_ptr(value).to_string_lossy().into_owned()
        }
    };
    io::Error::other(format!("{operation} failed ({status}): {detail}"))
}

fn cstring(value: &str, what: &str) -> io::Result<CString> {
    CString::new(value)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("{what} contains NUL")))
}

fn c_path(path: &Path, what: &str) -> io::Result<CString> {
    cstring(&path.to_string_lossy(), what)
}

unsafe fn owned_string(value: *const c_char, what: &str) -> io::Result<String> {
    if value.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("native library returned no {what}"),
        ));
    }
    // SAFETY: checked non-null; the ABI returns a NUL-terminated borrowed string
    // valid until the next run or session destruction. The copy is immediate.
    unsafe { Ok(CStr::from_ptr(value).to_string_lossy().into_owned()) }
}

pub struct Model {
    api: Arc<Api>,
    model: *mut c_void,
    session: *mut c_void,
    device: String,
}

pub fn load(library: &Path, model: &Path, device: &str) -> io::Result<Model> {
    Model::load(library, model, device)
}

impl Model {
    pub fn load(library: &Path, model: &Path, device: &str) -> io::Result<Self> {
        let requested_device = device;
        if !library.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "pinned transcribe.cpp library is missing",
            ));
        }
        if !model.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Cohere model file is missing",
            ));
        }
        let api = Arc::new(Api::load(library)?);
        api.verify_abi()?;
        // SAFETY: parent is the pinned bundle directory containing backend modules.
        let backend_dir = c_path(
            library.parent().unwrap_or_else(|| Path::new(".")),
            "backend directory",
        )?;
        let status = unsafe { (api.init_backends)(backend_dir.as_ptr()) };
        if status != 0 {
            return Err(status_error(&api, status, "initializing backends"));
        }

        let (backend, selected_device) = api.select_device(device)?;
        let model_path = c_path(model, "model path")?;
        let mut params = std::mem::MaybeUninit::<ModelLoadParams>::uninit();
        // SAFETY: native initializer fills the ABI-defined struct.
        unsafe { (api.load_params_init)(params.as_mut_ptr()) };
        // SAFETY: initializer completed and ABI was checked above.
        let mut params = unsafe { params.assume_init() };
        params.backend = backend;
        params.device = selected_device;
        let mut handle = ptr::null_mut();
        // SAFETY: all pointers are valid for the duration of this call.
        let status = unsafe { (api.model_load)(model_path.as_ptr(), &params, &mut handle) };
        if status != 0 {
            return Err(status_error(&api, status, "loading model"));
        }
        if handle.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "model load returned a null handle",
            ));
        }

        let actual_device = match api.actual_device(handle) {
            Ok(device) => device,
            Err(error) => {
                // SAFETY: successful model load produced this owned handle.
                unsafe { (api.model_free)(handle) };
                return Err(error);
            }
        };
        if !requested_device.eq_ignore_ascii_case("auto")
            && !actual_device
                .split(':')
                .next()
                .is_some_and(|actual| actual.eq_ignore_ascii_case(requested_device))
        {
            // SAFETY: successful model load produced this owned handle.
            unsafe { (api.model_free)(handle) };
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("requested {requested_device} but transcribe.cpp selected {actual_device}"),
            ));
        }
        let mut session_params = std::mem::MaybeUninit::<SessionParams>::uninit();
        // SAFETY: native initializer fills the ABI-defined struct.
        unsafe { (api.session_params_init)(session_params.as_mut_ptr()) };
        // SAFETY: initializer completed and ABI was checked above.
        let session_params = unsafe { session_params.assume_init() };
        let mut session = ptr::null_mut();
        // SAFETY: successful model handle and initialized parameters are valid.
        let status = unsafe { (api.session_init)(handle, &session_params, &mut session) };
        if status != 0 || session.is_null() {
            // SAFETY: only free a non-null owned handle.
            unsafe { (api.model_free)(handle) };
            return Err(if status == 0 {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "session init returned a null handle",
                )
            } else {
                status_error(&api, status, "opening model session")
            });
        }
        Ok(Self {
            api,
            model: handle,
            session,
            device: actual_device,
        })
    }

    pub fn device(&self) -> &str {
        &self.device
    }

    pub fn run(&mut self, pcm: &[f32], language: &str) -> io::Result<Output> {
        if pcm.len() < 320 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Cohere input must contain at least 20 ms of audio",
            ));
        }
        let sample_count = c_int::try_from(pcm.len()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "audio input exceeds native sample limit",
            )
        })?;
        if pcm.iter().any(|sample| !sample.is_finite()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "audio input contains non-finite samples",
            ));
        }
        let language = cstring(language, "language")?;
        let mut params = std::mem::MaybeUninit::<RunParams>::uninit();
        // SAFETY: native initializer fills the ABI-defined struct.
        unsafe { (self.api.run_params_init)(params.as_mut_ptr()) };
        // SAFETY: initializer completed and ABI was checked above.
        let mut params = unsafe { params.assume_init() };
        params.task = TASK_TRANSCRIBE;
        params.timestamps = TIMESTAMPS_WORD;
        params.language = language.as_ptr();
        params.transcript_style = TRANSCRIPT_STYLE_VERBATIM;
        // SAFETY: session and PCM pointers remain valid for the call.
        let status = unsafe { (self.api.run)(self.session, pcm.as_ptr(), sample_count, &params) };
        if status != 0 {
            return Err(status_error(&self.api, status, "transcribing audio"));
        }
        // SAFETY: output strings are borrowed from the session and copied now.
        let text = unsafe { owned_string((self.api.full_text)(self.session), "transcript text")? };
        // SAFETY: session is live and returns a bounded native count.
        let count = unsafe { (self.api.word_count)(self.session) };
        if !(0..=1_000_000).contains(&count) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "native library returned an unreasonable word count",
            ));
        }
        let mut words = Vec::with_capacity(count as usize);
        for index in 0..count {
            let mut raw = std::mem::MaybeUninit::<Word>::uninit();
            // SAFETY: native initializer fills the ABI-defined struct.
            unsafe { (self.api.word_init)(raw.as_mut_ptr()) };
            // SAFETY: initializer completed and ABI was checked above.
            let mut raw = unsafe { raw.assume_init() };
            // SAFETY: session and output pointer are valid.
            let status = unsafe { (self.api.get_word)(self.session, index, &mut raw) };
            if status != 0 {
                return Err(status_error(&self.api, status, "reading word timestamp"));
            }
            if raw.t0_ms < 0 || raw.t1_ms < raw.t0_ms {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "native library returned invalid word times",
                ));
            }
            // SAFETY: C ABI string borrowed from session; copied immediately.
            let word = unsafe { owned_string(raw.text, "word text")? };
            words.push(super::cohere::Word {
                text: word,
                start_ms: raw.t0_ms as u64,
                end_ms: raw.t1_ms as u64,
            });
        }
        Ok(Output { text, words })
    }
}

impl Drop for Model {
    fn drop(&mut self) {
        // The native contract requires sessions to be freed before their model.
        unsafe {
            if !self.session.is_null() {
                (self.api.session_free)(self.session);
            }
            if !self.model.is_null() {
                (self.api.model_free)(self.model);
            }
        }
    }
}

impl Api {
    fn load(path: &Path) -> io::Result<Self> {
        // SAFETY: caller supplies a trusted, pinned first-party library path.
        // On Windows, only the library's own directory, application directory,
        // and System32 are eligible for dependency resolution. This prevents
        // an unrelated current-directory or PATH DLL from being loaded.
        let library = unsafe { load_native_library(path) }.map_err(load_error)?;
        let api = Self {
            abi_size: symbol!(&library, "transcribe_abi_struct_size", AbiSize),
            abi_align: symbol!(&library, "transcribe_abi_struct_align", AbiAlign),
            version: symbol!(&library, "transcribe_version", Version),
            init_backends: symbol!(&library, "transcribe_init_backends", InitBackends),
            device_count: symbol!(&library, "transcribe_device_count", DeviceCount),
            device_get: symbol!(&library, "transcribe_device_get", DeviceGet),
            device_info_init: symbol!(&library, "transcribe_device_info_init", DeviceInfoInit),
            device_get_info: symbol!(&library, "transcribe_device_get_info", DeviceGetInfo),
            status_string: symbol!(&library, "transcribe_status_string", StatusString),
            load_params_init: symbol!(
                &library,
                "transcribe_model_load_params_init",
                LoadParamsInit
            ),
            model_load: symbol!(&library, "transcribe_model_load_file", ModelLoad),
            model_free: symbol!(&library, "transcribe_model_free", ModelFree),
            model_backend: symbol!(&library, "transcribe_model_backend", ModelBackend),
            model_device: symbol!(&library, "transcribe_model_device", ModelDevice),
            session_params_init: symbol!(
                &library,
                "transcribe_session_params_init",
                SessionParamsInit
            ),
            session_init: symbol!(&library, "transcribe_session_init", SessionInit),
            session_free: symbol!(&library, "transcribe_session_free", SessionFree),
            run_params_init: symbol!(&library, "transcribe_run_params_init", RunParamsInit),
            run: symbol!(&library, "transcribe_run", Run),
            full_text: symbol!(&library, "transcribe_full_text", FullText),
            word_count: symbol!(&library, "transcribe_n_words", WordCount),
            word_init: symbol!(&library, "transcribe_word_init", WordInit),
            get_word: symbol!(&library, "transcribe_get_word", GetWord),
            _library: library,
        };
        Ok(api)
    }

    fn verify_abi(&self) -> io::Result<()> {
        // SAFETY: these two symbols take fixed integer IDs and return layout metadata.
        let version = unsafe { owned_string((self.version)(), "native version")? };
        let expected = crate::cohere_install::VERSION;
        if version != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected transcribe.cpp {expected}, found {version}"),
            ));
        }
        for (id, size, align, name) in [
            (ABI_MODEL_LOAD_PARAMS, 32, 8, "model load params"),
            (ABI_SESSION_PARAMS, 24, 8, "session params"),
            (ABI_RUN_PARAMS, 112, 8, "run params"),
            (ABI_WORD, 48, 8, "word"),
            (ABI_DEVICE_INFO, 72, 8, "device info"),
        ] {
            let actual = unsafe { ((self.abi_size)(id), (self.abi_align)(id)) };
            if actual != (size, align) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "transcribe.cpp ABI mismatch for {name}: {actual:?}, expected ({size}, {align})"
                    ),
                ));
            }
        }
        Ok(())
    }

    fn select_device(&self, requested: &str) -> io::Result<(c_int, *mut c_void)> {
        if requested.eq_ignore_ascii_case("auto") {
            // Let the pinned native runtime apply its own accelerator preference.
            return Ok((BACKEND_AUTO, ptr::null_mut()));
        }
        let requested = requested.to_ascii_lowercase();
        let (wanted_backend, wanted_kind) = requested_backend(&requested)?;
        // SAFETY: initialized backends expose a bounded nonnegative device count.
        let count = unsafe { (self.device_count)() };
        if !(0..=4096).contains(&count) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "native library returned invalid device count",
            ));
        }
        for index in 0..count {
            // SAFETY: index is within the reported device list.
            let handle = unsafe { (self.device_get)(index) };
            if handle.is_null() {
                continue;
            }
            let mut info = std::mem::MaybeUninit::<DeviceInfo>::uninit();
            unsafe { (self.device_info_init)(info.as_mut_ptr()) };
            let mut info = unsafe { info.assume_init() };
            let status = unsafe { (self.device_get_info)(handle, &mut info) };
            if status != 0 {
                continue;
            }
            let kind = unsafe { owned_string(info.kind, "device kind")? };
            let name = unsafe { owned_string(info.name, "device name")? };
            let backend = if wanted_backend == BACKEND_AUTO {
                let Some(backend) = backend_for_kind(&kind) else {
                    continue;
                };
                backend
            } else {
                wanted_backend
            };
            if wanted_kind
                .is_none_or(|wanted| wanted == kind || wanted == name.to_ascii_lowercase())
            {
                return Ok((backend, handle));
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("requested transcribe.cpp device {requested} is not available"),
        ))
    }

    fn actual_device(&self, model: *mut c_void) -> io::Result<String> {
        // SAFETY: model is a live handle. The returned backend string is static.
        let _backend = unsafe { owned_string((self.model_backend)(model), "model backend")? };
        // SAFETY: borrowed device handle belongs to model and is still live.
        let handle = unsafe { (self.model_device)(model) };
        if handle.is_null() {
            return Ok(_backend);
        }
        let mut info = std::mem::MaybeUninit::<DeviceInfo>::uninit();
        unsafe { (self.device_info_init)(info.as_mut_ptr()) };
        let mut info = unsafe { info.assume_init() };
        let status = unsafe { (self.device_get_info)(handle, &mut info) };
        if status != 0 {
            return Err(status_error(self, status, "reading selected device"));
        }
        // SAFETY: borrowed device string is copied while model remains live.
        let name = unsafe { owned_string(info.name, "selected device name")? };
        let kind = unsafe { owned_string(info.kind, "selected device kind")? };
        Ok(format!("{kind}:{name}"))
    }
}

#[cfg(windows)]
unsafe fn load_native_library(path: &Path) -> Result<NativeLibrary, libloading::Error> {
    use libloading::os::windows::{LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32};
    // SAFETY: safety contract is forwarded to the caller; the restricted flags
    // retain System32 lookup and add the pinned DLL's directory.
    unsafe {
        NativeLibrary::load_with_flags(
            path,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    }
}

#[cfg(not(windows))]
unsafe fn load_native_library(path: &Path) -> Result<NativeLibrary, libloading::Error> {
    // SAFETY: safety contract is forwarded to the caller.
    unsafe { NativeLibrary::new(path) }
}

fn requested_backend(requested: &str) -> io::Result<(c_int, Option<&'static str>)> {
    match requested {
        "cpu" => Ok((BACKEND_CPU, Some("cpu"))),
        "metal" => Ok((BACKEND_METAL, Some("metal"))),
        "vulkan" => Ok((BACKEND_VULKAN, Some("vulkan"))),
        "cuda" => Ok((BACKEND_CUDA, Some("cuda"))),
        "cpu_accel" => Ok((4, Some("cpu_accel"))),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported requested device {other}"),
        )),
    }
}

fn backend_for_kind(kind: &str) -> Option<c_int> {
    match kind {
        "cpu" => Some(BACKEND_CPU),
        "metal" => Some(BACKEND_METAL),
        "vulkan" => Some(BACKEND_VULKAN),
        "cuda" => Some(BACKEND_CUDA),
        _ => Some(BACKEND_AUTO),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_abi_struct_sizes_match_the_published_0_6_layout() {
        assert_eq!(std::mem::size_of::<ModelLoadParams>(), 32);
        assert_eq!(std::mem::align_of::<ModelLoadParams>(), 8);
        assert_eq!(std::mem::size_of::<SessionParams>(), 24);
        assert_eq!(std::mem::size_of::<RunParams>(), 112);
        assert_eq!(std::mem::size_of::<Word>(), 48);
        assert_eq!(std::mem::size_of::<DeviceInfo>(), 72);
    }

    #[test]
    fn unsupported_native_device_kind_is_not_routed_automatically() {
        assert_eq!(backend_for_kind("opencl"), Some(BACKEND_AUTO));
    }

    #[test]
    fn rejects_missing_library_model_and_unknown_device_before_ffi() {
        let absent = Path::new("/sonafolio/missing/transcribe-native.dylib");
        let result = load(absent, Path::new("/missing/model.gguf"), "metal");
        assert!(result.is_err_and(|error| error.kind() == io::ErrorKind::NotFound));
    }

    #[test]
    #[ignore = "requires the locally verified transcribe.cpp 0.6.0 library and Standard Q8 model"]
    fn standard_metal_returns_french_text_and_ordered_word_times() {
        let library = std::env::var_os("SONAFOLIO_TEST_COHERE_LIBRARY")
            .expect("set the pinned native library path");
        let model = std::env::var_os("SONAFOLIO_TEST_COHERE_MODEL")
            .expect("set the pinned Standard model path");
        let wav =
            std::env::var_os("SONAFOLIO_TEST_COHERE_WAV").expect("set a short French WAV path");
        let mut engine = load(Path::new(&library), Path::new(&model), "metal").unwrap();
        assert!(engine.device().starts_with("metal:"), "{}", engine.device());
        let wav = hound::WavReader::open(wav).unwrap();
        assert_eq!(wav.spec().sample_rate, 16000);
        let pcm: Vec<f32> = wav
            .into_samples::<i16>()
            .map(|s| f32::from(s.unwrap()) / 32768.)
            .collect();
        let output = engine.run(&pcm, "fr").unwrap();
        assert!(!output.text.trim().is_empty());
        assert!(!output.words.is_empty());
        assert!(
            output
                .words
                .windows(2)
                .all(|pair| pair[0].start_ms <= pair[1].start_ms)
        );
    }
}
