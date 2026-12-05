//! Same-user local bridge for the packaged Chrome companion.
pub mod companion;
#[cfg(any(windows, unix))]
pub mod desktop_ipc;
mod transport;
pub use transport::connect as transport_connect;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::ImageFormat;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use url::Url;
use uuid::Uuid;

pub const HOST_NAME: &str = "ai.sonafolio.meeting";
pub const EXTENSION_ID: &str = "dpcehelioamjefefinbbbmmglebpobae";

/// A store item gets its signing identity from the publisher dashboard.
/// Only identities fixed in this build can connect to the native host.
pub fn store_extension_id() -> Option<&'static str> {
    match option_env!("SONAFOLIO_CHROME_STORE_ID") {
        Some(id) => valid_extension_id(id).then_some(id),
        None if option_env!("SONAFOLIO_CHROME_STORE_AVAILABLE") == Some("1") => Some(EXTENSION_ID),
        None => None,
    }
}

fn companion_ids(store: Option<&str>) -> impl Iterator<Item = &str> {
    std::iter::once(EXTENSION_ID)
        .chain(store.filter(|id| *id != EXTENSION_ID && valid_extension_id(id)))
}

pub fn companion_origins() -> Vec<String> {
    companion_ids(store_extension_id())
        .map(|id| format!("chrome-extension://{id}/"))
        .collect()
}

pub fn companion_origin_allowed(origin: &str) -> bool {
    companion_ids(store_extension_id()).any(|id| origin_allowed(origin, id))
}
pub const MAXIMUM_MESSAGE_BYTES: usize = 768 * 1024;
pub const MAXIMUM_IMAGE_BYTES: usize = 512 * 1024;
const MAXIMUM_IMAGE_BASE64_BYTES: usize = MAXIMUM_IMAGE_BYTES.div_ceil(3) * 4;
const MAXIMUM_AUDIO_BASE64_BYTES: usize = 8536;

/// Generate a fresh eight-character pairing code using the platform CSPRNG.
pub fn generate_pairing_code() -> String {
    Uuid::new_v4().simple().to_string()[..8].to_ascii_uppercase()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    #[serde(default = "protocol_version")]
    pub version: u8,
    #[serde(default)]
    pub kind: String,
    pub pairing_code: Option<String>,
    pub binding_token: Option<String>,
    pub session_id: Option<String>,
    pub url: Option<String>,
    pub image_base64: Option<String>,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub capture_age_ms: i32,
    pub pcm_base64: Option<String>,
    #[serde(default)]
    pub sequence: u64,
    #[serde(default)]
    pub sample_offset: u64,
    pub hint: Option<String>,
    pub name: Option<String>,
}

fn protocol_version() -> u8 {
    1
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Response {
    pub ok: bool,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_packet_samples: Option<u32>,
}

impl Response {
    pub fn new_for_host(ok: bool, status: &str) -> Self {
        Self {
            ok,
            status: status.to_owned(),
            binding_token: None,
            session_id: None,
            audio_packet_samples: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SessionSnapshot {
    pub session_id: String,
    pub session_directory: PathBuf,
    pub elapsed_ms: i64,
    pub paused: bool,
}

#[derive(Clone, Debug)]
pub struct BrowserEvent {
    pub session_id: String,
    pub elapsed_ms: i64,
    pub provider: String,
    pub kind: BrowserEventKind,
}

#[derive(Clone, Debug)]
pub enum BrowserEventKind {
    AudioStarted,
    AudioEnded,
    Audio {
        sequence: u64,
        sample_offset: u64,
        capture_age_ms: u32,
        pcm_s16le: Vec<u8>,
    },
    Slide {
        path: PathBuf,
        sha256: String,
        pinned: bool,
        hint: Option<String>,
    },
    Hint {
        text: String,
    },
    Speaker {
        name: String,
    },
    SpeakerClear,
}

/// A short-lived request that must be approved in the active desktop recording.
#[derive(Clone, Debug)]
pub struct PairingRequest {
    pub id: String,
    pub session_id: String,
    pub url: String,
    pub mode: String,
    expires: Instant,
    approved: bool,
}

#[derive(Default)]
pub struct PairingApproval(Mutex<Option<PairingRequest>>);
impl PairingApproval {
    pub fn approve_companion(&self, session_id: &str, url: &str, mode: &str) -> Option<String> {
        if provider_for(url).is_none() || !matches!(mode, "audio-only" | "slides-audio" | "slides")
        {
            return None;
        }
        let mut pending = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if pending
            .as_ref()
            .is_some_and(|request| request.expires > Instant::now())
        {
            return None;
        }
        let id = random_token();
        *pending = Some(PairingRequest {
            id: id.clone(),
            session_id: session_id.into(),
            url: url.into(),
            mode: mode.into(),
            expires: Instant::now() + Duration::from_secs(12),
            approved: true,
        });
        Some(id)
    }

    pub fn pending(&self) -> Option<PairingRequest> {
        let mut pending = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if pending
            .as_ref()
            .is_some_and(|p| p.expires <= Instant::now())
        {
            *pending = None;
        }
        pending.as_ref().filter(|p| !p.approved).cloned()
    }
    pub fn decide(&self, id: &str, approve: bool) {
        let mut pending = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = pending
            .as_mut()
            .filter(|p| p.id == id && p.expires > Instant::now())
        {
            if approve {
                p.approved = true;
            } else {
                *pending = None;
            }
        }
    }
    fn clear(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[derive(Clone)]
pub struct BridgeOptions {
    pub pairing_code: String,
    pub pairing_approval: Arc<PairingApproval>,
    pub allow_tab_audio: Arc<AtomicBool>,
    pub current_session: Arc<dyn Fn() -> Option<SessionSnapshot> + Send + Sync>,
    pub on_event: Arc<dyn Fn(BrowserEvent) -> Result<(), String> + Send + Sync>,
    /// Ask the recorder to make an explicitly requested, currently bound tab the audio source.
    pub request_tab_audio: Option<TabAudioRequest>,
}

pub type TabAudioRequest = Arc<dyn Fn(&str) -> Result<(), &'static str> + Send + Sync>;

pub struct Bridge {
    inner: Arc<Mutex<Handler>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Bridge {
    pub fn new(options: BridgeOptions) -> io::Result<Self> {
        if options.pairing_code.len() != 8
            || !options
                .pairing_code
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The browser pairing code must contain eight hexadecimal digits.",
            ));
        }
        let inner = Arc::new(Mutex::new(Handler {
            pairing_code: options.pairing_code.to_ascii_uppercase(),
            pairing_approval: options.pairing_approval,
            bound_mode: None,
            allow_tab_audio: options.allow_tab_audio,
            current_session: options.current_session,
            on_event: options.on_event,
            request_tab_audio: options.request_tab_audio,
            session_id: None,
            bound_url: None,
            token: None,
            last_pair_attempt: None,
            previous_hash: None,
            image_budget_session: None,
            image_count: 0,
            image_bytes: 0,
            last_image: None,
            audio_started: false,
            audio_switch_requires_pairing: false,
            audio_sequence: 0,
            audio_offset: 0,
            disposed: false,
        }));
        Ok(Self {
            inner,
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        })
    }

    /// Start one same-user listener thread. A response is written for each framed request.
    pub fn start(&mut self) -> io::Result<()> {
        if self.thread.is_some() {
            return Ok(());
        }
        let listener = transport::bind()?;
        let inner = Arc::clone(&self.inner);
        let stop = Arc::clone(&self.stop);
        self.thread = Some(
            thread::Builder::new()
                .name("sonafolio-browser-bridge".into())
                .spawn(move || {
                    while !stop.load(Ordering::Acquire) {
                        match listener.accept() {
                            Ok(mut stream) => {
                                if stop.load(Ordering::Acquire) {
                                    break;
                                }
                                let reply = process_one(&mut stream, &inner);
                                if !stop.load(Ordering::Acquire)
                                    && let Ok(reply) = reply
                                {
                                    let _ = write_frame(&mut stream, &reply);
                                }
                            }
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                                ) =>
                            {
                                thread::sleep(Duration::from_millis(10))
                            }
                            Err(_) => {
                                if !stop.load(Ordering::Acquire) {
                                    thread::sleep(Duration::from_millis(100));
                                }
                            }
                        }
                    }
                })?,
        );
        Ok(())
    }

    /// Also used by protocol tests and hosts embedded in a parent application.
    pub fn handle(&self, request: Request) -> Response {
        handle_request(&self.inner, request)
    }

    /// Revoke the current tab token when the recording pauses, stops or changes session.
    pub fn invalidate_binding(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pairing_approval
            .clear();
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .reset_binding();
    }

    /// Change tab audio permission without replacing the meeting's slides and speaker binding.
    pub fn set_tab_audio(&self, enabled: bool) {
        let mut handler = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let changed = handler.allow_tab_audio.swap(enabled, Ordering::AcqRel) != enabled;
        if !enabled {
            if handler.audio_started
                && let Some(session) = (handler.current_session)()
            {
                handler.end_audio(&session);
            }
            handler.audio_started = false;
            handler.audio_sequence = 0;
            handler.audio_offset = 0;
            if changed && handler.token.is_some() {
                handler.audio_switch_requires_pairing = true;
            }
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            // Unstarted bridges must never send a wake frame to the shared
            // endpoint. On Windows cancel this listener thread's synchronous IO
            // directly, so Stop also unblocks a client that connected but sent
            // no frame. Unix uses a local wake connection.
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                // A stop can race the listener's next synchronous call. Retry cancellation
                // until the worker has observed the stop flag and exited.
                while !thread.is_finished() {
                    transport::cancel_listener(thread.as_raw_handle() as _);
                    thread::sleep(Duration::from_millis(10));
                }
            }
            #[cfg(unix)]
            transport::wake_listener();
            let _ = thread.join();
        }
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .disposed = true;
    }
}

struct Handler {
    pairing_code: String,
    pairing_approval: Arc<PairingApproval>,
    bound_mode: Option<String>,
    allow_tab_audio: Arc<AtomicBool>,
    current_session: Arc<dyn Fn() -> Option<SessionSnapshot> + Send + Sync>,
    on_event: Arc<dyn Fn(BrowserEvent) -> Result<(), String> + Send + Sync>,
    request_tab_audio: Option<TabAudioRequest>,
    session_id: Option<String>,
    bound_url: Option<String>,
    token: Option<String>,
    last_pair_attempt: Option<Instant>,
    previous_hash: Option<String>,
    image_budget_session: Option<String>,
    image_count: u32,
    image_bytes: u64,
    last_image: Option<Instant>,
    audio_started: bool,
    audio_switch_requires_pairing: bool,
    audio_sequence: u64,
    audio_offset: u64,
    disposed: bool,
}

impl Handler {
    fn tab_audio_request(&self, request: &Request) -> Option<(TabAudioRequest, String)> {
        if self.disposed
            || request.kind != "audio-start"
            || request.version != 1
            || self.audio_switch_requires_pairing
            || self.bound_mode.as_deref() == Some("slides")
            || self.allow_tab_audio.load(Ordering::Acquire)
        {
            return None;
        }
        let callback = self.request_tab_audio.as_ref()?;
        let url = request.url.as_deref()?;
        provider_for(url)?;
        let session = (self.current_session)()?;
        (!session.paused && self.matches_binding(request, &session, url))
            .then(|| (Arc::clone(callback), session.session_id))
    }

    fn handle(&mut self, request: Request) -> Response {
        match self.handle_inner(request) {
            Ok(response) => response,
            Err(error) => Response::new_for_host(false, error),
        }
    }

    fn handle_inner(&mut self, request: Request) -> Result<Response, &'static str> {
        if self.disposed || request.version != 1 {
            return Err("unsupported");
        }
        let url = request.url.as_deref().ok_or("unsupported-page")?;
        if url.len() > 4096 || url.chars().any(char::is_control) {
            return Err("unsupported-page");
        }
        let provider = provider_for(url).ok_or("unsupported-page")?;
        let context = (self.current_session)();
        let Some(context) = context else {
            self.pairing_approval.clear();
            self.reset_binding();
            return Err("no-recording");
        };
        if context.paused {
            self.pairing_approval.clear();
            self.reset_binding();
            return Err("paused");
        }

        if request.kind == "health" {
            return Ok(Response::new_for_host(true, "recording"));
        }
        if request.kind == "pair-cancel" {
            let mut pending = self
                .pairing_approval
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if pending.as_ref().is_some_and(|p| {
                Some(p.id.as_str()) == request.binding_token.as_deref()
                    && p.url == url
                    && p.session_id == context.session_id
            }) {
                *pending = None;
            }
            return Ok(Response::new_for_host(true, "cancelled"));
        }
        if request.kind == "pair-request" {
            let mode = request
                .hint
                .as_deref()
                .filter(|m| matches!(*m, "slides" | "audio-only" | "slides-audio"))
                .ok_or("unsupported-mode")?;
            let mut pending = self
                .pairing_approval
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if pending.as_ref().is_some_and(|p| p.expires > Instant::now()) {
                return Err("request-pending");
            }
            let id = random_token();
            *pending = Some(PairingRequest {
                id: id.clone(),
                session_id: context.session_id,
                url: url.to_owned(),
                mode: mode.to_owned(),
                expires: Instant::now() + Duration::from_secs(90),
                approved: false,
            });
            let mut response = Response::new_for_host(true, "approval-needed");
            response.binding_token = Some(id);
            return Ok(response);
        }
        let mut approved_mode = None;
        if request.kind == "pair-approved" {
            let mut pending = self
                .pairing_approval
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let p = pending
                .as_ref()
                .filter(|p| {
                    p.expires > Instant::now()
                        && Some(p.id.as_str()) == request.binding_token.as_deref()
                        && p.session_id == context.session_id
                        && p.url == url
                })
                .ok_or("approval-expired")?;
            if !p.approved {
                return Err("approval-needed");
            }
            approved_mode = Some(p.mode.clone());
            *pending = None;
        }
        if request.kind == "pair" || approved_mode.is_some() {
            if approved_mode.is_none()
                && self
                    .last_pair_attempt
                    .is_some_and(|last| last.elapsed() < Duration::from_secs(1))
            {
                return Err("try-again");
            }
            self.last_pair_attempt = Some(Instant::now());
            if approved_mode.is_none()
                && request.pairing_code.as_deref() != Some(&self.pairing_code)
            {
                return Err("invalid-code");
            }
            if approved_mode.is_none() {
                self.pairing_approval.clear();
            }
            self.reset_binding();
            self.bound_mode = approved_mode;
            if self.image_budget_session.as_deref() != Some(&context.session_id) {
                self.image_budget_session = Some(context.session_id.clone());
                self.image_count = 0;
                self.image_bytes = 0;
            }
            let token = random_token();
            self.session_id = Some(context.session_id.clone());
            self.bound_url = Some(url.to_owned());
            self.token = Some(token.clone());
            let mut response = Response::new_for_host(true, "paired");
            response.binding_token = Some(token);
            response.session_id = Some(context.session_id);
            return Ok(response);
        }

        if !self.matches_binding(&request, &context, url) {
            return Err("binding-expired");
        }
        if matches!(
            (self.bound_mode.as_deref(), request.kind.as_str()),
            (Some("slides"), "audio-start" | "audio") | (Some("audio-only"), "slide" | "pinned")
        ) {
            return Err("mode-not-authorized");
        }
        match request.kind.as_str() {
            "status" => Ok(Response::new_for_host(true, "recording")),
            "stop" => {
                self.reset_binding();
                Ok(Response::new_for_host(true, "stopped"))
            }
            "audio-start" => self.start_audio(&context),
            "audio-stop" => {
                self.end_audio(&context);
                self.audio_started = false;
                self.audio_sequence = 0;
                self.audio_offset = 0;
                Ok(Response::new_for_host(true, "audio-stopped"))
            }
            "audio" => self.audio(request, &context),
            "slide" | "pinned" => self.slide(request, &context, provider),
            "speaker" => self.speaker(request, &context, provider),
            "speaker-clear" => {
                validate_age(request.capture_age_ms, 2000)?;
                self.emit(
                    &context,
                    request.capture_age_ms,
                    BrowserEventKind::SpeakerClear,
                )?;
                Ok(Response::new_for_host(true, "cleared"))
            }
            "hint" => self.hint(request, &context, provider),
            _ => Err("unsupported-kind"),
        }
    }

    fn matches_binding(&self, request: &Request, context: &SessionSnapshot, url: &str) -> bool {
        self.token.as_deref() == request.binding_token.as_deref()
            && self.session_id.as_deref() == request.session_id.as_deref()
            && self.session_id.as_deref() == Some(&context.session_id)
            && self.bound_url.as_deref() == Some(url)
    }

    fn start_audio(&mut self, context: &SessionSnapshot) -> Result<Response, &'static str> {
        if !self.allow_tab_audio.load(Ordering::Acquire) {
            return Err("audio-unavailable");
        }
        let event = BrowserEvent {
            session_id: context.session_id.clone(),
            elapsed_ms: context.elapsed_ms.max(0),
            provider: self.current_provider(),
            kind: BrowserEventKind::AudioStarted,
        };
        if (self.on_event)(event).is_err() {
            return Err("audio-switch-failed");
        }
        self.audio_started = true;
        self.audio_sequence = 0;
        self.audio_offset = 0;
        if (self.on_event)(BrowserEvent {
            session_id: context.session_id.clone(),
            elapsed_ms: context.elapsed_ms.max(0),
            provider: self.current_provider(),
            kind: BrowserEventKind::Hint { text: "Remote audio is limited to the paired Chrome meeting tab. System audio is excluded.".into() },
        }).is_err() {
            self.end_audio(context);
            self.audio_started = false;
            return Err("audio-switch-failed");
        }
        let mut response = Response::new_for_host(true, "audio-ready");
        response.audio_packet_samples = Some(800);
        Ok(response)
    }

    fn audio(
        &mut self,
        request: Request,
        context: &SessionSnapshot,
    ) -> Result<Response, &'static str> {
        if !self.audio_started {
            return Err("audio-unavailable");
        }
        if request.capture_age_ms < 0 || request.capture_age_ms > 1000 {
            return Err("stale-capture");
        }
        let Some(encoded) = request.pcm_base64.as_deref() else {
            return Err("invalid-pcm");
        };
        if encoded.len() > MAXIMUM_AUDIO_BASE64_BYTES
            || !matches!(encoded.len(), 2136 | 8536)
            || !encoded.is_ascii()
        {
            self.audio_started = false;
            return Err("invalid-pcm");
        }
        let pcm = STANDARD.decode(encoded).map_err(|_| "invalid-pcm")?;
        if !matches!(pcm.len(), 1600 | 6400)
            || request.sequence != self.audio_sequence
            || request.sample_offset != self.audio_offset
        {
            self.audio_started = false;
            return Err("invalid-pcm");
        }
        let samples = pcm.len() / 2;
        let elapsed_ms = context
            .elapsed_ms
            .saturating_sub(i64::from(request.capture_age_ms))
            .max(0);
        (self.on_event)(BrowserEvent {
            session_id: context.session_id.clone(),
            elapsed_ms,
            provider: self.current_provider(),
            kind: BrowserEventKind::Audio {
                sequence: request.sequence,
                sample_offset: request.sample_offset,
                capture_age_ms: request.capture_age_ms as u32,
                pcm_s16le: pcm,
            },
        })
        .map_err(|_| "audio-binding-expired")?;
        self.audio_sequence = self.audio_sequence.checked_add(1).ok_or("invalid-pcm")?;
        self.audio_offset = self
            .audio_offset
            .checked_add(samples as u64)
            .ok_or("invalid-pcm")?;
        Ok(Response::new_for_host(true, "audio-accepted"))
    }

    fn slide(
        &mut self,
        request: Request,
        context: &SessionSnapshot,
        provider: &'static str,
    ) -> Result<Response, &'static str> {
        let hint = clean_text(request.hint, 180).map_err(|_| "invalid-message")?;
        let pinned = request.kind == "pinned";
        validate_age(request.capture_age_ms, 5000)?;
        let encoded = request.image_base64.ok_or("invalid-image")?;
        if encoded.len() > MAXIMUM_IMAGE_BASE64_BYTES || !encoded.is_ascii() {
            return Err("invalid-image");
        }
        if self
            .last_image
            .is_some_and(|last| last.elapsed() < Duration::from_millis(500))
        {
            return Err("rate-limited");
        }
        let image = STANDARD.decode(encoded).map_err(|_| "invalid-image")?;
        if image.len() < 4
            || image.len() > MAXIMUM_IMAGE_BYTES
            || image.get(..2) != Some(&[0xff, 0xd8])
            || !(32..=1920).contains(&request.width)
            || !(32..=1920).contains(&request.height)
        {
            return Err("invalid-image");
        }
        let reader = image::ImageReader::with_format(Cursor::new(&image), ImageFormat::Jpeg);
        let dimensions = reader.into_dimensions().map_err(|_| "invalid-image")?;
        if dimensions != (request.width, request.height) {
            return Err("invalid-image");
        }
        image::ImageReader::with_format(Cursor::new(&image), ImageFormat::Jpeg)
            .decode()
            .map_err(|_| "invalid-image")?;
        let hash = hex::encode(Sha256::digest(&image));
        if !pinned && self.previous_hash.as_deref() == Some(&hash) {
            return Ok(Response::new_for_host(true, "unchanged"));
        }
        if self.image_count >= 1000
            || self.image_bytes.saturating_add(image.len() as u64) > 256 * 1024 * 1024
        {
            return Err("session-limit");
        }
        let directory = context.session_directory.join("notebook").join("slides");
        fs::create_dir_all(&directory).map_err(|_| "capture-failed")?;
        let path = save_slide(&directory, &image).map_err(|_| "capture-failed")?;

        if !self.session_still_active(&context.session_id) {
            let _ = fs::remove_file(path);
            return Err("binding-expired");
        }
        let current = (self.current_session)().expect("checked active session");
        let elapsed = current
            .elapsed_ms
            .saturating_sub(i64::from(request.capture_age_ms))
            .max(0);
        let event = BrowserEvent {
            session_id: current.session_id,
            elapsed_ms: elapsed,
            provider: self.current_provider(),
            kind: BrowserEventKind::Slide {
                path: path.clone(),
                sha256: hash.clone(),
                pinned,
                hint,
            },
        };
        if (self.on_event)(event).is_err() {
            let _ = fs::remove_file(path);
            return Err("capture-failed");
        }
        self.last_image = Some(Instant::now());
        self.image_count += 1;
        self.image_bytes += image.len() as u64;
        if !pinned {
            self.previous_hash = Some(hash);
        }
        let _ = provider;
        Ok(Response::new_for_host(true, "saved"))
    }

    fn speaker(
        &mut self,
        request: Request,
        context: &SessionSnapshot,
        _provider: &'static str,
    ) -> Result<Response, &'static str> {
        validate_age(request.capture_age_ms, 2000)?;
        let name = clean_text(request.name, 100).map_err(|_| "invalid-message")?;
        let Some(name) = name else {
            return Err("missing-name");
        };
        self.emit(
            context,
            request.capture_age_ms,
            BrowserEventKind::Speaker { name },
        )?;
        Ok(Response::new_for_host(true, "saved"))
    }

    fn hint(
        &mut self,
        request: Request,
        context: &SessionSnapshot,
        _provider: &'static str,
    ) -> Result<Response, &'static str> {
        validate_age(request.capture_age_ms, 5000)?;
        let hint = clean_text(request.hint, 180).map_err(|_| "invalid-message")?;
        let Some(text) = hint else {
            return Err("missing-hint");
        };
        self.emit(
            context,
            request.capture_age_ms,
            BrowserEventKind::Hint { text },
        )?;
        Ok(Response::new_for_host(true, "saved"))
    }

    fn emit(
        &self,
        context: &SessionSnapshot,
        capture_age_ms: i32,
        kind: BrowserEventKind,
    ) -> Result<(), &'static str> {
        if !self.session_still_active(&context.session_id) {
            return Err("binding-expired");
        }
        let latest = (self.current_session)().ok_or("binding-expired")?;
        (self.on_event)(BrowserEvent {
            session_id: latest.session_id,
            elapsed_ms: latest
                .elapsed_ms
                .saturating_sub(i64::from(capture_age_ms))
                .max(0),
            provider: self.current_provider(),
            kind,
        })
        .map_err(|_| "capture-failed")?;
        Ok(())
    }

    fn session_still_active(&self, expected: &str) -> bool {
        (self.current_session)()
            .is_some_and(|current| !current.paused && current.session_id == expected)
    }

    fn reset_binding(&mut self) {
        if self.audio_started
            && let Some(session) = (self.current_session)()
        {
            self.end_audio(&session);
        }
        self.session_id = None;
        self.bound_mode = None;
        self.bound_url = None;
        self.token = None;
        self.previous_hash = None;
        self.last_image = None;
        self.audio_started = false;
        self.audio_switch_requires_pairing = false;
        self.audio_sequence = 0;
        self.audio_offset = 0;
    }

    fn current_provider(&self) -> String {
        provider_for(self.bound_url.as_deref().unwrap_or(""))
            .unwrap_or("Unknown")
            .to_owned()
    }

    fn end_audio(&self, session: &SessionSnapshot) {
        let _ = (self.on_event)(BrowserEvent {
            session_id: session.session_id.clone(),
            elapsed_ms: session.elapsed_ms.max(0),
            provider: self.current_provider(),
            kind: BrowserEventKind::AudioEnded,
        });
    }
}

fn validate_age(age_ms: i32, maximum: i32) -> Result<(), &'static str> {
    if (0..=maximum).contains(&age_ms) {
        Ok(())
    } else {
        Err("stale-capture")
    }
}

fn clean_text(value: Option<String>, maximum: usize) -> Result<Option<String>, ()> {
    let Some(value) = value else { return Ok(None) };
    if value.chars().count() > maximum || value.chars().any(char::is_control) {
        return Err(());
    }
    let value = value.trim().to_owned();
    Ok((!value.is_empty()).then_some(value))
}

fn random_token() -> String {
    Uuid::new_v4().simple().to_string() + &Uuid::new_v4().simple().to_string()
}

fn save_slide(directory: &Path, image: &[u8]) -> io::Result<PathBuf> {
    let path = directory.join(format!("{}.jpg", Uuid::new_v4().simple()));
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    if let Err(error) = output.write_all(image).and_then(|_| output.sync_all()) {
        let _ = fs::remove_file(&path);
        return Err(error);
    }
    Ok(path)
}

pub fn provider_for(address: &str) -> Option<&'static str> {
    let url = Url::parse(address).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port_or_known_default() != Some(443)
    {
        return None;
    }
    match url.host_str()? {
        "meet.google.com"
            if {
                let code = url
                    .path()
                    .strip_prefix('/')
                    .unwrap_or("")
                    .trim_end_matches('/');
                let parts: Vec<_> = code.split('-').collect();
                code.len() <= 128
                    && parts.len() == 3
                    && parts.iter().all(|part| {
                        !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphabetic())
                    })
                    && !url.path().ends_with("//")
            } =>
        {
            Some("Google Meet")
        }
        "teams.microsoft.com" | "teams.live.com" | "teams.cloud.microsoft" => Some("Teams web"),
        host if zoom_host(host) && zoom_id(url.path(), false).is_some() => Some("Zoom web"),
        _ => None,
    }
}

fn zoom_host(host: &str) -> bool {
    host == "zoom.us"
        || host
            .strip_suffix(".zoom.us")
            .is_some_and(|label| !label.is_empty())
}

fn zoom_id(path: &str, invitation: bool) -> Option<&str> {
    let parts: Vec<_> = path
        .strip_prefix('/')?
        .trim_end_matches('/')
        .split('/')
        .collect();
    let id = match parts.as_slice() {
        ["wc", id, "join" | "start"] | ["wc", "join", id] => *id,
        ["j", id] if invitation => *id,
        _ => return None,
    };
    ((9..=11).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_digit())).then_some(id)
}

pub fn meeting_identity(address: &str) -> Option<String> {
    let url = Url::parse(address).ok()?;
    let host = url.host_str()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    if zoom_host(host) {
        return Some(format!("Zoom · {}", zoom_id(url.path(), true)?));
    }
    let provider = provider_for(address)?;
    let path = url.path().trim_end_matches('/');
    if provider == "Teams web"
        && !path.starts_with("/l/meetup-join/")
        && !path.starts_with("/meet/")
    {
        return None;
    }
    Some(format!("{host}{path}"))
}

fn process_one(stream: &mut impl ReadWrite, handler: &Mutex<Handler>) -> io::Result<Response> {
    let Some(bytes) = read_frame(stream)? else {
        return Ok(Response::new_for_host(false, "invalid-message"));
    };
    let request: Request = match parse_request(&bytes) {
        Ok(request) => request,
        Err(_) => return Ok(Response::new_for_host(false, "invalid-message")),
    };
    Ok(handle_request(handler, request))
}

fn handle_request(handler: &Mutex<Handler>, request: Request) -> Response {
    let (authorize, session_id) = {
        let mut locked = handler.lock().unwrap_or_else(|error| error.into_inner());
        match locked.tab_audio_request(&request) {
            Some(request) => request,
            None => return locked.handle(request),
        }
    };
    // The recorder may revoke or enable the bridge before replying. Revalidate the binding
    // and current session after authorization without holding this lock across the callback.
    if let Err(status) = authorize(&session_id) {
        return Response::new_for_host(false, status);
    }
    handler
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .handle(request)
}

fn parse_request(bytes: &[u8]) -> serde_json::Result<Request> {
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for byte in bytes {
        if quoted {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                quoted = false;
            }
        } else {
            match *byte {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    depth += 1;
                    if depth > 8 {
                        return Err(<serde_json::Error as serde::de::Error>::custom(
                            "JSON nesting exceeds 8",
                        ));
                    }
                }
                b'}' | b']' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    serde_json::from_slice(bytes)
}

trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

pub fn read_frame(stream: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut prefix = [0; 4];
    match stream.read(&mut prefix[..1])? {
        0 => return Ok(None),
        1 => {}
        _ => unreachable!(),
    }
    stream.read_exact(&mut prefix[1..])?;
    let length = u32::from_le_bytes(prefix) as usize;
    if length == 0 || length > MAXIMUM_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid browser message size.",
        ));
    }
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes)?;
    Ok(Some(bytes))
}

pub fn write_frame(stream: &mut impl Write, response: &Response) -> io::Result<()> {
    let bytes = serde_json::to_vec(response).map_err(io::Error::other)?;
    if bytes.is_empty() || bytes.len() > MAXIMUM_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid browser reply size.",
        ));
    }
    stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
    stream.write_all(&bytes)?;
    stream.flush()
}

#[derive(Serialize)]
struct HostManifest<'a> {
    name: &'static str,
    description: &'static str,
    path: &'a str,
    #[serde(rename = "type")]
    host_type: &'static str,
    allowed_origins: Vec<String>,
}

/// Write a Chrome Native Messaging host manifest at an explicitly supplied path.
/// This never edits Chrome preferences, profile directories, or registry keys.
pub fn write_host_manifest(executable: &Path, destination: &Path) -> io::Result<()> {
    let executable = executable.canonicalize()?;
    let path = executable
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Host path must be Unicode."))?;
    let manifest = HostManifest {
        name: HOST_NAME,
        description: "Sonafolio explicit meeting slide and tab audio capture",
        path,
        host_type: "stdio",
        allowed_origins: companion_origins(),
    };
    if let Some(parent) = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    file.write_all(&bytes)?;
    file.sync_all()
}

fn valid_extension_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| (b'a'..=b'p').contains(&byte))
}

pub fn origin_allowed(origin: &str, extension_id: &str) -> bool {
    valid_extension_id(extension_id) && origin == format!("chrome-extension://{extension_id}/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn store_identity_is_exact_and_preserves_the_pilot_extension() {
        assert_eq!(companion_ids(None).collect::<Vec<_>>(), [EXTENSION_ID]);
        assert_eq!(companion_ids(Some(EXTENSION_ID)).count(), 1);
        assert_eq!(companion_ids(Some("chrome-extension://*")).count(), 1);
        let store_id = "abcdefghijklmnopabcdefghijklmnop";
        assert_eq!(
            companion_ids(Some(store_id)).collect::<Vec<_>>(),
            [EXTENSION_ID, store_id]
        );
        assert!(!origin_allowed(
            &format!("chrome-extension://{store_id}/other"),
            store_id
        ));
    }

    fn snapshot(root: &Path, elapsed_ms: i64) -> SessionSnapshot {
        SessionSnapshot {
            session_id: "session-1".into(),
            session_directory: root.to_owned(),
            elapsed_ms,
            paused: false,
        }
    }

    fn request(kind: &str, url: &str, token: Option<&str>, session_id: Option<&str>) -> Request {
        Request {
            version: 1,
            kind: kind.into(),
            pairing_code: None,
            binding_token: token.map(str::to_owned),
            session_id: session_id.map(str::to_owned),
            url: Some(url.into()),
            image_base64: None,
            width: 0,
            height: 0,
            capture_age_ms: 0,
            pcm_base64: None,
            sequence: 0,
            sample_offset: 0,
            hint: None,
            name: None,
        }
    }

    fn bridge(
        root: &Path,
        paused: Arc<AtomicBool>,
        events: Arc<Mutex<Vec<BrowserEvent>>>,
        allow_audio: bool,
    ) -> Bridge {
        let session = Arc::new(Mutex::new(snapshot(root, 4200)));
        let current = {
            let session = Arc::clone(&session);
            move || {
                let mut value = session.lock().unwrap().clone();
                value.paused = paused.load(Ordering::Relaxed);
                Some(value)
            }
        };
        let on_event = {
            let events = Arc::clone(&events);
            move |event| {
                events.lock().unwrap().push(event);
                Ok(())
            }
        };
        Bridge::new(BridgeOptions {
            pairing_code: "ABCD1234".into(),
            pairing_approval: Arc::default(),
            allow_tab_audio: Arc::new(AtomicBool::new(allow_audio)),
            current_session: Arc::new(current),
            on_event: Arc::new(on_event),
            request_tab_audio: None,
        })
        .unwrap()
    }

    #[test]
    fn approval_is_scoped_to_session_url_mode_and_one_request() {
        let root = tempfile::tempdir().unwrap();
        let approval = Arc::new(PairingApproval::default());
        let paused = Arc::new(AtomicBool::new(false));
        let session = Arc::new(Mutex::new(snapshot(root.path(), 0)));
        let session_copy = Arc::clone(&session);
        let paused_copy = Arc::clone(&paused);
        let bridge = Bridge::new(BridgeOptions {
            pairing_code: "ABCD1234".into(),
            pairing_approval: Arc::clone(&approval),
            allow_tab_audio: Arc::new(AtomicBool::new(true)),
            current_session: Arc::new(move || {
                let mut s = session_copy.lock().unwrap().clone();
                s.paused = paused_copy.load(Ordering::Acquire);
                Some(s)
            }),
            on_event: Arc::new(|_| Ok(())),
            request_tab_audio: None,
        })
        .unwrap();
        let url = "https://meet.google.com/abc-defg-hij";
        let mut start = request("pair-request", url, None, None);
        start.hint = Some("slides".into());
        let begun = bridge.handle(start.clone());
        assert_eq!(begun.status, "approval-needed");
        let id = begun.binding_token.unwrap();
        assert_eq!(bridge.handle(start).status, "request-pending");
        let poll = request("pair-approved", url, Some(&id), None);
        assert_eq!(bridge.handle(poll.clone()).status, "approval-needed");
        approval.decide(&id, true);
        assert_eq!(
            bridge
                .handle(request(
                    "pair-approved",
                    "https://meet.google.com/xxx-yyyy-zzz",
                    Some(&id),
                    None
                ))
                .status,
            "approval-expired"
        );
        let paired = bridge.handle(poll.clone());
        assert!(paired.ok);
        assert_eq!(bridge.handle(poll).status, "approval-expired");
        let token = paired.binding_token.unwrap();
        let session_id = paired.session_id.unwrap();
        assert_eq!(
            bridge
                .handle(request("audio-start", url, Some(&token), Some(&session_id)))
                .status,
            "mode-not-authorized"
        );
        paused.store(true, Ordering::Release);
        bridge.invalidate_binding();
        assert_eq!(
            bridge
                .handle(request("status", url, Some(&token), Some(&session_id)))
                .status,
            "paused"
        );
        paused.store(false, Ordering::Release);
        let mut next = request("pair-request", url, None, None);
        next.hint = Some("audio-only".into());
        let id = bridge.handle(next.clone()).binding_token.unwrap();
        approval.decide(&id, false);
        assert_eq!(
            bridge
                .handle(request("pair-approved", url, Some(&id), None))
                .status,
            "approval-expired"
        );
        let id = bridge.handle(next.clone()).binding_token.unwrap();
        approval.decide(&id, true);
        session.lock().unwrap().session_id = "new-session".into();
        assert_eq!(
            bridge
                .handle(request("pair-approved", url, Some(&id), None))
                .status,
            "approval-expired"
        );
        approval.clear();
        let id = bridge.handle(next).binding_token.unwrap();
        approval.decide(&id, true);
        let paired = bridge.handle(request("pair-approved", url, Some(&id), None));
        assert!(paired.ok);
        assert_eq!(
            bridge
                .handle(request(
                    "slide",
                    url,
                    paired.binding_token.as_deref(),
                    paired.session_id.as_deref()
                ))
                .status,
            "mode-not-authorized"
        );
    }

    #[test]
    fn provider_and_extension_origin_are_exact() {
        assert_eq!(
            provider_for("https://meet.google.com/abc-defg-hij"),
            Some("Google Meet")
        );
        assert!(provider_for("https://meet.google.com.evil.example/abc-defg-hij").is_none());
        assert_eq!(
            provider_for("https://meet.google.com/A-bC-def/"),
            Some("Google Meet")
        );
        assert!(provider_for("https://meet.google.com/a1-bc-def").is_none());
        assert!(provider_for("https://alice@teams.microsoft.com/v2/").is_none());
        assert_eq!(
            provider_for("https://teams.microsoft.com/v2/?secret=1"),
            Some("Teams web")
        );
        assert!(origin_allowed(
            "chrome-extension://dpcehelioamjefefinbbbmmglebpobae/",
            EXTENSION_ID
        ));
        assert!(!origin_allowed(
            "chrome-extension://dpcehelioamjefefinbbbmmglepboae/",
            EXTENSION_ID
        ));
    }

    #[test]
    fn speaker_observations_require_the_paired_tab_and_a_fresh_timestamp() {
        let root = tempfile::tempdir().unwrap();
        let paused = Arc::new(AtomicBool::new(false));
        let events = Arc::new(Mutex::new(Vec::new()));
        let bridge = bridge(root.path(), Arc::clone(&paused), Arc::clone(&events), false);
        let url = "https://meet.google.com/abc-defg-hij";
        let mut pair = request("pair", url, None, None);
        pair.pairing_code = Some("ABCD1234".into());
        let pair = bridge.handle(pair);
        assert!(pair.ok);
        let mut speaker = request(
            "speaker",
            url,
            pair.binding_token.as_deref(),
            pair.session_id.as_deref(),
        );
        speaker.name = Some("Marie".into());
        speaker.capture_age_ms = 2_001;
        assert!(!bridge.handle(speaker.clone()).ok);
        speaker.capture_age_ms = 500;
        let mut wrong_tab = speaker.clone();
        wrong_tab.url = Some("https://meet.google.com/xyz-abcd-efg".into());
        assert!(!bridge.handle(wrong_tab).ok);
        assert!(bridge.handle(speaker.clone()).ok);
        let mut clear = request(
            "speaker-clear",
            url,
            pair.binding_token.as_deref(),
            pair.session_id.as_deref(),
        );
        clear.capture_age_ms = 2001;
        assert_eq!(bridge.handle(clear.clone()).status, "stale-capture");
        clear.capture_age_ms = 300;
        let mut wrong = clear.clone();
        wrong.binding_token = Some("wrong".into());
        assert_eq!(bridge.handle(wrong).status, "binding-expired");
        assert!(bridge.handle(clear).ok);
        paused.store(true, Ordering::Relaxed);
        assert!(!bridge.handle(speaker).ok);
        let item = events.lock().unwrap();
        assert_eq!(item.len(), 2);
        assert!(matches!(item[1].kind, BrowserEventKind::SpeakerClear));
        assert_eq!(item[1].elapsed_ms, 3900);
        assert_eq!(item[0].elapsed_ms, 3700);
        assert!(matches!(&item[0].kind, BrowserEventKind::Speaker { name } if name == "Marie"));
    }

    #[test]
    fn native_frames_are_little_endian_and_bounded() {
        let payload = br#"{"version":1,"kind":"status"}"#;
        let mut bytes = (payload.len() as u32).to_le_bytes().to_vec();
        bytes.extend_from_slice(payload);
        assert_eq!(
            read_frame(&mut Cursor::new(bytes)).unwrap().unwrap(),
            payload
        );

        let oversized = ((MAXIMUM_MESSAGE_BYTES + 1) as u32).to_le_bytes();
        assert_eq!(
            read_frame(&mut Cursor::new(oversized)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_named_pipe_roundtrips_synthetic_protocol_requests() {
        use std::io::Write;

        let root = tempfile::tempdir().unwrap();
        let session = SessionSnapshot {
            session_id: "pipe-test-session".into(),
            session_directory: root.path().to_owned(),
            elapsed_ms: 1250,
            paused: false,
        };
        let bridge = Bridge::new(BridgeOptions {
            pairing_code: "A1B2C3D4".into(),
            pairing_approval: Arc::default(),
            allow_tab_audio: Arc::new(AtomicBool::new(false)),
            current_session: Arc::new(move || Some(session.clone())),
            on_event: Arc::new(|_| Ok(())),
            request_tab_audio: None,
        })
        .unwrap();
        // Isolate from the real per-user endpoint and any concurrent Sonafolio
        // instance: the test still exercises the same named-pipe transport and ACL.
        let pipe_name = format!(r"\\.\pipe\Sonafolio.Browser.Test.{}", Uuid::new_v4());
        let listener = transport::bind_named(&pipe_name).unwrap();
        assert!(
            matches!(transport::bind_named(&pipe_name), Err(error) if error.kind() == io::ErrorKind::AddrInUse)
        );
        let handler = Arc::clone(&bridge.inner);
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let mut stream = listener.accept().unwrap();
                let response = process_one(&mut stream, &handler).unwrap();
                write_frame(&mut stream, &response).unwrap();
            }
        });

        let mut pair = request("pair", "https://meet.google.com/abc-defg-hij", None, None);
        pair.pairing_code = Some("A1B2C3D4".into());
        let mut stream = transport::connect_named(&pipe_name).unwrap();
        let payload = serde_json::to_vec(&pair).unwrap();
        stream
            .write_all(&(payload.len() as u32).to_le_bytes())
            .unwrap();
        stream.write_all(&payload).unwrap();
        stream.flush().unwrap();
        let response: Response =
            serde_json::from_slice(&read_frame(&mut stream).unwrap().expect("pair response"))
                .unwrap();
        assert!(response.ok, "pair failed with status: {}", response.status);
        assert_eq!(response.session_id.as_deref(), Some("pipe-test-session"));

        // The app's native bridge processes one framed request per connection.
        let mut stream = transport::connect_named(&pipe_name).unwrap();
        let status = request(
            "status",
            "https://meet.google.com/abc-defg-hij",
            response.binding_token.as_deref(),
            response.session_id.as_deref(),
        );
        let payload = serde_json::to_vec(&status).unwrap();
        stream
            .write_all(&(payload.len() as u32).to_le_bytes())
            .unwrap();
        stream.write_all(&payload).unwrap();
        stream.flush().unwrap();
        let reply: Response =
            serde_json::from_slice(&read_frame(&mut stream).unwrap().expect("status response"))
                .unwrap();
        assert!(reply.ok);
        assert_eq!(reply.status, "recording");
        server.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_stop_cancels_a_client_that_sent_no_frame() {
        use std::{os::windows::io::AsRawHandle, sync::mpsc};

        let pipe_name = format!(r"\\.\pipe\Sonafolio.Browser.Test.{}", Uuid::new_v4());
        let listener = transport::bind_named(&pipe_name).unwrap();
        let (accepted_tx, accepted_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut stream = listener.accept().unwrap();
            accepted_tx.send(()).unwrap();
            let _ = read_frame(&mut stream);
        });
        let _client = transport::connect_named(&pipe_name).unwrap();
        accepted_rx.recv().unwrap();
        // Let the worker enter its synchronous ReadFile before cancellation.
        thread::sleep(Duration::from_millis(100));
        transport::cancel_listener(worker.as_raw_handle() as _);
        worker.join().unwrap();
    }

    #[test]
    fn pairing_is_throttled_and_binding_is_scoped_to_url_and_session() {
        let root = tempfile::tempdir().unwrap();
        let bridge = bridge(
            root.path(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(Vec::new())),
            true,
        );
        let mut pair = request("pair", "https://meet.google.com/abc-defg-hij", None, None);
        pair.pairing_code = Some("ABCD1234".into());
        let paired = bridge.handle(pair);
        assert!(paired.ok);
        assert_eq!(
            bridge
                .handle(request(
                    "status",
                    "https://meet.google.com/xyz-uvwx-rst",
                    paired.binding_token.as_deref(),
                    paired.session_id.as_deref()
                ))
                .status,
            "binding-expired"
        );
        assert!(
            bridge
                .handle(request(
                    "status",
                    "https://meet.google.com/abc-defg-hij",
                    paired.binding_token.as_deref(),
                    paired.session_id.as_deref()
                ))
                .ok
        );
    }

    #[test]
    fn pause_revokes_token_before_capture_events_are_saved() {
        let root = tempfile::tempdir().unwrap();
        let paused = Arc::new(AtomicBool::new(false));
        let events = Arc::new(Mutex::new(Vec::new()));
        let bridge = bridge(root.path(), Arc::clone(&paused), Arc::clone(&events), true);
        let mut pair = request("pair", "https://teams.live.com/v2/", None, None);
        pair.pairing_code = Some("ABCD1234".into());
        let paired = bridge.handle(pair);
        paused.store(true, Ordering::Relaxed);
        let response = bridge.handle(request(
            "hint",
            "https://teams.live.com/v2/",
            paired.binding_token.as_deref(),
            paired.session_id.as_deref(),
        ));
        assert_eq!(response.status, "paused");
        assert!(events.lock().unwrap().is_empty());
    }

    #[test]
    fn audio_requires_explicit_opt_in_and_enforces_exact_packet_order() {
        let root = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let bridge = bridge(
            root.path(),
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&events),
            false,
        );
        let mut pair = request("pair", "https://teams.live.com/v2/", None, None);
        pair.pairing_code = Some("ABCD1234".into());
        let paired = bridge.handle(pair);
        assert_eq!(
            bridge
                .handle(request(
                    "audio-start",
                    "https://teams.live.com/v2/",
                    paired.binding_token.as_deref(),
                    paired.session_id.as_deref()
                ))
                .status,
            "audio-unavailable"
        );
        assert!(events.lock().unwrap().is_empty());
    }

    #[test]
    fn only_a_current_binding_can_request_tab_audio_and_a_retired_tab_cannot_reclaim_it() {
        let root = tempfile::tempdir().unwrap();
        let current = snapshot(root.path(), 4000);
        let enabled = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = Arc::clone(&requests);
        let approved = Arc::clone(&enabled);
        let bridge = Bridge::new(BridgeOptions {
            pairing_code: "ABCD1234".into(),
            pairing_approval: Arc::default(),
            allow_tab_audio: enabled,
            current_session: Arc::new(move || Some(current.clone())),
            on_event: Arc::new(|_| Ok(())),
            request_tab_audio: Some(Arc::new(move |session| {
                assert_eq!(session, "session-1");
                calls.fetch_add(1, Ordering::Relaxed);
                approved.store(true, Ordering::Release);
                Ok(())
            })),
        })
        .unwrap();
        let url = "https://teams.live.com/v2/";
        assert_eq!(
            bridge
                .handle(request("audio-start", url, Some("bad"), Some("session-1")))
                .status,
            "binding-expired"
        );
        assert_eq!(requests.load(Ordering::Relaxed), 0);
        let mut pair = request("pair", url, None, None);
        pair.pairing_code = Some("ABCD1234".into());
        let paired = bridge.handle(pair);
        let bound = |kind| {
            request(
                kind,
                url,
                paired.binding_token.as_deref(),
                paired.session_id.as_deref(),
            )
        };
        assert!(bridge.handle(bound("audio-start")).ok);
        assert_eq!(requests.load(Ordering::Relaxed), 1);
        bridge.set_tab_audio(false);
        assert_eq!(
            bridge.handle(bound("audio-start")).status,
            "audio-unavailable"
        );
        assert!(bridge.handle(bound("status")).ok);
        assert_eq!(requests.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn audio_stream_end_is_emitted_for_explicit_stop() {
        let root = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let bridge = bridge(
            root.path(),
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&events),
            true,
        );
        let mut pair = request("pair", "https://teams.live.com/v2/", None, None);
        pair.pairing_code = Some("ABCD1234".into());
        let paired = bridge.handle(pair);
        let token = paired.binding_token.as_deref();
        let session = paired.session_id.as_deref();
        assert_eq!(
            bridge
                .handle(request(
                    "audio-start",
                    "https://teams.live.com/v2/",
                    token,
                    session
                ))
                .status,
            "audio-ready"
        );
        assert_eq!(
            bridge
                .handle(request(
                    "audio-stop",
                    "https://teams.live.com/v2/",
                    token,
                    session
                ))
                .status,
            "audio-stopped"
        );
        let events = events.lock().unwrap();
        assert!(matches!(events[0].kind, BrowserEventKind::AudioStarted));
        assert!(matches!(events[1].kind, BrowserEventKind::Hint { .. }));
        assert!(matches!(events[2].kind, BrowserEventKind::AudioEnded));
    }

    #[test]
    fn slide_is_fully_decoded_and_emits_provider_hint_and_session_path() {
        let root = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let bridge = bridge(
            root.path(),
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&events),
            false,
        );
        let url = "https://meet.google.com/abc-defg-hij";
        let mut pair = request("pair", url, None, None);
        pair.pairing_code = Some("ABCD1234".into());
        let paired = bridge.handle(pair);

        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&image::DynamicImage::new_rgb8(32, 32))
            .unwrap();
        let mut slide = request(
            "slide",
            url,
            paired.binding_token.as_deref(),
            paired.session_id.as_deref(),
        );
        slide.width = 32;
        slide.height = 32;
        slide.image_base64 = Some(STANDARD.encode(jpeg));
        slide.hint = Some("shared slide".into());
        assert_eq!(bridge.handle(slide).status, "saved");
        let events = events.lock().unwrap();
        assert_eq!(events[0].provider, "Google Meet");
        let BrowserEventKind::Slide { path, hint, .. } = &events[0].kind else {
            panic!("expected slide event")
        };
        assert_eq!(hint.as_deref(), Some("shared slide"));
        assert!(path.starts_with(root.path().join("notebook").join("slides")));
        assert!(path.exists());
    }
}
