//! OpenAI-compatible remote chat and Whisper transcription transport.
//!
//! This crate deliberately keeps request and response contents out of diagnostics. It does not
//! perform network activity until a `Client` method is called.

use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::multipart::{Form, Part};
use reqwest::{Client as HttpClient, Method, Response, StatusCode};
use serde_json::{Value, json};
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::time::Duration;
use tokio::runtime::Builder;
use tokio::time::Instant;
use url::Url;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_CHAT_PROMPT: usize = 1_048_576;
const MAX_CHAT_RESPONSE: usize = 16 * 1024 * 1024;
const MAX_JSON_RESPONSE: usize = 4 * 1024 * 1024;
const MAX_SSE_LINE: usize = 1024 * 1024;
const MAX_WAV: usize = 32 * 1024 * 1024;
const MAX_METADATA: usize = 16 * 1024;
const MAX_SEGMENTS: usize = 10_000;

/// Safe, matchable failures. Variants contain only endpoint origin and status, never request
/// contents, API keys, or server-provided error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    InvalidEndpoint(&'static str),
    InvalidInput(&'static str),
    Cancelled,
    Deadline {
        origin: String,
    },
    Unreachable {
        origin: String,
    },
    HttpStatus {
        origin: String,
        status: u16,
        transient: bool,
        redirect: bool,
    },
    Protocol(&'static str),
    ResponseTooLarge,
    ClientSetup,
    WorkerStopped,
}

impl Error {
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Deadline { .. }
                | Self::Unreachable { .. }
                | Self::HttpStatus {
                    transient: true,
                    ..
                }
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEndpoint(reason) => write!(f, "invalid inference endpoint: {reason}"),
            Self::InvalidInput(reason) => write!(f, "invalid inference request: {reason}"),
            Self::Cancelled => f.write_str("inference request cancelled"),
            Self::Deadline { origin } => {
                write!(f, "request to {origin} exceeded the configured time limit")
            }
            Self::Unreachable { origin } => write!(f, "could not reach {origin}"),
            Self::HttpStatus {
                origin,
                status,
                redirect,
                ..
            } => {
                write!(f, "{origin} answered HTTP {status}")?;
                if *redirect {
                    f.write_str(" (redirects are not followed; configure the final address)")?;
                }
                Ok(())
            }
            Self::Protocol(message) => f.write_str(message),
            Self::ResponseTooLarge => {
                f.write_str("inference endpoint response exceeded the size limit")
            }
            Self::ClientSetup => f.write_str("could not initialize the secure HTTP client"),
            Self::WorkerStopped => f.write_str("inference transport worker stopped unexpectedly"),
        }
    }
}

impl std::error::Error for Error {}

/// Validated remote endpoint. Debug intentionally redacts the authorization header.
#[derive(Clone)]
pub struct Endpoint {
    base: Url,
    origin: String,
    model: String,
    authorization: Option<HeaderValue>,
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint")
            .field("base", &self.base.as_str())
            .field("origin", &self.origin)
            .field("model", &self.model)
            .field(
                "authorization",
                &self.authorization.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

impl Endpoint {
    pub fn new(base: &str, model: &str, key: Option<String>) -> Result<Self, Error> {
        if base.len() > 8192
            || base.trim() != base
            || base.chars().any(char::is_control)
            || !(base
                .get(..7)
                .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
                || base
                    .get(..8)
                    .is_some_and(|s| s.eq_ignore_ascii_case("https://")))
        {
            return Err(Error::InvalidEndpoint(
                "address must be an absolute HTTP or HTTPS URL",
            ));
        }
        let mut parsed = Url::parse(base)
            .map_err(|_| Error::InvalidEndpoint("address must be an absolute HTTP or HTTPS URL"))?;
        if !matches!(parsed.scheme(), "http" | "https")
            || parsed.host().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(Error::InvalidEndpoint(
                "use HTTP or HTTPS without credentials, query, or fragment",
            ));
        }
        if model.len() > MAX_METADATA || model.chars().any(char::is_control) {
            return Err(Error::InvalidInput("model name is invalid or too long"));
        }

        let authorization = match key {
            Some(key) if key.trim().is_empty() => None,
            Some(key) => {
                if key.len() > 4096 || !valid_bearer_token(&key) {
                    return Err(Error::InvalidInput(
                        "API key contains unsupported characters",
                    ));
                }
                let mut value = HeaderValue::from_str(&format!("Bearer {key}"))
                    .map_err(|_| Error::InvalidInput("API key contains unsupported characters"))?;
                value.set_sensitive(true);
                Some(value)
            }
            None => None,
        };

        let origin = parsed.origin().ascii_serialization();
        // Keep configured subpaths, but treat terminal /v1 as a path alias rather than allowing
        // request routes to become /v1/v1/....
        let path = parsed.path().trim_end_matches('/').to_owned();
        if path.len() >= 3 && path[path.len() - 3..].eq_ignore_ascii_case("/v1") {
            parsed.set_path(&path[..path.len() - 3]);
        } else {
            parsed.set_path(&path);
        }
        Ok(Self {
            base: parsed,
            origin,
            model: model.to_owned(),
            authorization,
        })
    }

    /// Origin without credentials or path, suitable for diagnostics and vault scoping.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Canonical URL base, without a terminal `/v1` alias and without secrets.
    pub fn base(&self) -> &str {
        self.base.as_str()
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn is_plain_http(&self) -> bool {
        self.base.scheme() == "http"
    }

    fn route(&self, path: &str) -> Result<Url, Error> {
        let mut url = self.base.clone();
        let root = url.path().trim_end_matches('/');
        url.set_path(&format!("{root}/v1/{path}"));
        Ok(url)
    }
}

fn valid_bearer_token(key: &str) -> bool {
    // RFC 6750 b64token, with the extra restriction that padding may only trail.
    let mut padding = false;
    let mut saw_token = false;
    for byte in key.bytes() {
        if byte == b'=' {
            padding = true;
        } else if byte.is_ascii_alphanumeric() || b"-._~+/".contains(&byte) {
            if padding {
                return false;
            }
            saw_token = true;
        } else {
            return false;
        }
    }
    saw_token
}

/// A task with optional application instructions in a separate chat role.
#[derive(Clone, Copy)]
pub struct ChatPrompt<'a> {
    pub system: Option<&'a str>,
    pub user: &'a str,
}

impl<'a> From<&'a str> for ChatPrompt<'a> {
    fn from(user: &'a str) -> Self {
        Self { system: None, user }
    }
}

impl ChatPrompt<'_> {
    pub fn messages(self) -> Value {
        let mut messages = Vec::with_capacity(2);
        if let Some(instructions) = self.system {
            messages.push(json!({"role": "system", "content": instructions}));
        }
        messages.push(json!({"role": "user", "content": self.user}));
        Value::Array(messages)
    }
}

/// OpenAI-compatible remote inference client. `reqwest::Client` and `Endpoint` are both Sync;
/// the synchronous operations use an isolated worker thread so callers need no async runtime.
#[derive(Clone)]
pub struct Client {
    http: HttpClient,
    endpoint: Endpoint,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl Client {
    pub fn new(endpoint: Endpoint) -> Result<Self, Error> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let builder = HttpClient::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy();
        let http = builder.build().map_err(|_| Error::ClientSetup)?;
        Ok(Self { http, endpoint })
    }

    pub fn chat(
        &self,
        prompt: &str,
        max_tokens: usize,
        temperature: Option<f32>,
        timeout: Duration,
        cancelled: &AtomicBool,
        on_text: impl FnMut(&str),
    ) -> Result<ChatCompletion, Error> {
        self.chat_with_prompt(
            prompt.into(),
            max_tokens,
            temperature,
            timeout,
            cancelled,
            on_text,
        )
    }

    pub fn chat_with_prompt(
        &self,
        prompt: ChatPrompt<'_>,
        max_tokens: usize,
        temperature: Option<f32>,
        timeout: Duration,
        cancelled: &AtomicBool,
        mut on_text: impl FnMut(&str),
    ) -> Result<ChatCompletion, Error> {
        validate_timeout(timeout)?;
        if prompt
            .user
            .len()
            .saturating_add(prompt.system.unwrap_or_default().len())
            > MAX_CHAT_PROMPT
            || max_tokens == 0
            || max_tokens > 131_072
        {
            return Err(Error::InvalidInput(
                "prompt or token limit is outside the supported bounds",
            ));
        }
        if temperature.is_some_and(|t| !t.is_finite() || !(0.0..=2.0).contains(&t)) {
            return Err(Error::InvalidInput(
                "temperature must be finite and between 0 and 2",
            ));
        }
        let (tx, rx) = mpsc::sync_channel::<String>(16);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                run_runtime(|| async {
                    cancellable(
                        self.chat_async(
                            prompt,
                            max_tokens,
                            temperature,
                            timeout.min(REQUEST_TIMEOUT),
                            cancelled,
                            tx,
                        ),
                        timeout,
                        cancelled,
                        &self.endpoint,
                    )
                    .await?
                })
            });
            while let Ok(delta) = rx.recv() {
                if !cancelled.load(Ordering::Acquire) {
                    on_text(&delta);
                }
            }
            worker.join().unwrap_or(Err(Error::WorkerStopped))
        })
    }

    async fn chat_async(
        &self,
        prompt: ChatPrompt<'_>,
        max_tokens: usize,
        temperature: Option<f32>,
        timeout: Duration,
        cancelled: &AtomicBool,
        delta_tx: SyncSender<String>,
    ) -> Result<ChatCompletion, Error> {
        check_cancelled(cancelled)?;
        let mut body = json!({
            "messages": prompt.messages(),
            "max_tokens": max_tokens,
            "stream": true,
            "stream_options": {"include_usage": true},
        });
        if !self.endpoint.model.is_empty() {
            body["model"] = Value::String(self.endpoint.model.clone());
        }
        if let Some(temperature) = temperature {
            body["temperature"] = json!(temperature);
        }
        let mut request = self
            .http
            .request(Method::POST, self.endpoint.route("chat/completions")?)
            .json(&body);
        if let Some(auth) = &self.endpoint.authorization {
            request = request.header(AUTHORIZATION, auth.clone());
        }
        let response = send(request, &self.endpoint, timeout, cancelled).await?;
        ensure_success(response.status(), &self.endpoint)?;
        if response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(';')
                    .next()
                    .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
            })
        {
            let bytes = read_bounded(
                response,
                MAX_JSON_RESPONSE,
                timeout,
                cancelled,
                &self.endpoint,
            )
            .await?;
            let root: Value = serde_json::from_slice(&bytes)
                .map_err(|_| Error::Protocol("chat endpoint returned invalid JSON"))?;
            let choice = root
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|a| a.first());
            let text = choice
                .and_then(|c| c.pointer("/message/content"))
                .and_then(Value::as_str)
                .ok_or(Error::Protocol("chat endpoint returned no completion text"))?
                .to_owned();
            if !text.is_empty() {
                let _ = delta_tx.send(text.clone());
            }
            let model = bounded_string(root.get("model"), MAX_METADATA);
            return Ok(ChatCompletion { text, model });
        }

        let mut response = response;
        let mut line = Vec::new();
        let mut text = String::new();
        let mut model = None;
        let mut finish_seen = false;
        let mut done = false;
        let mut total = 0usize;
        while let Some(chunk) =
            next_chunk(&mut response, timeout, cancelled, &self.endpoint).await?
        {
            total = total
                .checked_add(chunk.len())
                .ok_or(Error::ResponseTooLarge)?;
            if total > MAX_CHAT_RESPONSE {
                return Err(Error::ResponseTooLarge);
            }
            for byte in chunk {
                if byte == b'\n' {
                    process_sse_line(
                        &line,
                        &mut text,
                        &mut model,
                        &mut finish_seen,
                        &mut done,
                        &delta_tx,
                    )?;
                    line.clear();
                    if done {
                        break;
                    }
                } else if byte != b'\r' {
                    if line.len() >= MAX_SSE_LINE {
                        return Err(Error::ResponseTooLarge);
                    }
                    line.push(byte);
                }
            }
            if done {
                break;
            }
        }
        if !done && !line.is_empty() {
            process_sse_line(
                &line,
                &mut text,
                &mut model,
                &mut finish_seen,
                &mut done,
                &delta_tx,
            )?;
        }
        if !done && !finish_seen {
            return Err(Error::Protocol(
                "chat response ended before generation completed",
            ));
        }
        Ok(ChatCompletion { text, model })
    }

    pub fn transcribe(
        &self,
        wav: &[u8],
        language: Option<&str>,
        prompt: Option<&str>,
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> Result<Transcription, Error> {
        validate_timeout(timeout)?;
        if wav.is_empty() || wav.len() > MAX_WAV {
            return Err(Error::InvalidInput("WAV data is empty or too large"));
        }
        validate_metadata(language, "language")?;
        validate_metadata(prompt, "prompt")?;
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    run_runtime(|| async {
                        self.transcribe_async(
                            wav.to_vec(),
                            language.map(str::to_owned),
                            prompt.map(str::to_owned),
                            timeout,
                            cancelled,
                        )
                        .await
                    })
                })
                .join()
                .unwrap_or(Err(Error::WorkerStopped))
        })
    }

    async fn transcribe_async(
        &self,
        wav: Vec<u8>,
        language: Option<String>,
        prompt: Option<String>,
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> Result<Transcription, Error> {
        for attempt in 1..=3 {
            let result = cancellable(
                self.transcribe_once(
                    &wav,
                    language.as_deref(),
                    prompt.as_deref(),
                    timeout.min(REQUEST_TIMEOUT),
                    cancelled,
                ),
                timeout,
                cancelled,
                &self.endpoint,
            )
            .await
            .flatten();
            match result {
                Ok(result) => return Ok(result),
                Err(error) if error.is_transient() && attempt < 3 => {
                    cancellable(
                        tokio::time::sleep(Duration::from_secs(2 * attempt)),
                        REQUEST_TIMEOUT,
                        cancelled,
                        &self.endpoint,
                    )
                    .await?;
                }
                Err(error) => return Err(error),
            }
        }
        Err(Error::WorkerStopped)
    }

    async fn transcribe_once(
        &self,
        wav: &[u8],
        language: Option<&str>,
        prompt: Option<&str>,
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> Result<Transcription, Error> {
        check_cancelled(cancelled)?;
        let file = Part::bytes(wav.to_vec())
            .file_name("segment.wav")
            .mime_str("audio/wav")
            .map_err(|_| Error::ClientSetup)?;
        let mut form = Form::new()
            .part("file", file)
            .text("model", self.endpoint.model.clone())
            .text("response_format", "verbose_json")
            .text("temperature", "0");
        if let Some(language) = language.filter(|s| !s.is_empty()) {
            form = form.text("language", language.to_owned());
        }
        if let Some(prompt) = prompt.filter(|s| !s.is_empty()) {
            form = form.text("prompt", prompt.to_owned());
        }
        let mut request = self
            .http
            .post(self.endpoint.route("audio/transcriptions")?)
            .multipart(form);
        if let Some(auth) = &self.endpoint.authorization {
            request = request.header(AUTHORIZATION, auth.clone());
        }
        let response = send(request, &self.endpoint, timeout, cancelled).await?;
        ensure_success(response.status(), &self.endpoint)?;
        let bytes = read_bounded(
            response,
            MAX_JSON_RESPONSE,
            timeout,
            cancelled,
            &self.endpoint,
        )
        .await?;
        let root: Value = serde_json::from_slice(&bytes)
            .map_err(|_| Error::Protocol("transcription endpoint returned invalid JSON"))?;
        let text = root
            .get("text")
            .and_then(Value::as_str)
            .ok_or(Error::Protocol("transcription endpoint returned no text"))?
            .trim()
            .to_owned();
        let mut no_speech_probability: Option<f64> = None;
        if let Some(segments) = root.get("segments").and_then(Value::as_array) {
            if segments.len() > MAX_SEGMENTS {
                return Err(Error::ResponseTooLarge);
            }
            for segment in segments {
                if let Some(value) = segment
                    .get("no_speech_prob")
                    .and_then(Value::as_f64)
                    .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
                {
                    no_speech_probability =
                        Some(no_speech_probability.map_or(value, |p| p.min(value)));
                }
            }
        }
        let language = root
            .get("language")
            .and_then(Value::as_str)
            .and_then(whisper_language_code);
        Ok(Transcription {
            text,
            language,
            no_speech_probability,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatCompletion {
    pub text: String,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Transcription {
    pub text: String,
    pub language: Option<String>,
    pub no_speech_probability: Option<f64>,
}

fn validate_timeout(timeout: Duration) -> Result<(), Error> {
    if timeout.is_zero() || timeout > Duration::from_secs(1800) {
        return Err(Error::InvalidInput(
            "timeout must be between 1 ms and 30 minutes",
        ));
    }
    Ok(())
}

fn validate_metadata(value: Option<&str>, field: &'static str) -> Result<(), Error> {
    if value.is_some_and(|v| v.len() > MAX_METADATA || v.chars().any(char::is_control)) {
        return Err(Error::InvalidInput(match field {
            "language" => "language is invalid or too long",
            _ => "prompt is invalid or too long",
        }));
    }
    Ok(())
}

fn run_runtime<F, Fut, T>(make: F) -> Result<T, Error>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, Error>>,
{
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Error::ClientSetup)?;
    let result = runtime.block_on(make());
    // Dropping a Tokio runtime would wait for any platform DNS lookup still in progress.
    runtime.shutdown_background();
    result
}

async fn cancellation(cancelled: &AtomicBool) {
    loop {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn cancellable<F: Future>(
    future: F,
    timeout: Duration,
    cancelled: &AtomicBool,
    endpoint: &Endpoint,
) -> Result<F::Output, Error> {
    let deadline = Instant::now() + timeout;
    tokio::pin!(future);
    let timer = tokio::time::sleep_until(deadline);
    tokio::pin!(timer);
    tokio::select! {
        biased;
        _ = cancellation(cancelled) => Err(Error::Cancelled),
        _ = &mut timer => Err(Error::Deadline { origin: endpoint.origin.clone() }),
        output = &mut future => Ok(output),
    }
}

async fn send(
    request: reqwest::RequestBuilder,
    endpoint: &Endpoint,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Response, Error> {
    check_cancelled(cancelled)?;
    let result = cancellable(request.send(), timeout, cancelled, endpoint).await?;
    result.map_err(|_| Error::Unreachable {
        origin: endpoint.origin.clone(),
    })
}

fn ensure_success(status: StatusCode, endpoint: &Endpoint) -> Result<(), Error> {
    if status.is_success() {
        return Ok(());
    }
    let code = status.as_u16();
    Err(Error::HttpStatus {
        origin: endpoint.origin.clone(),
        status: code,
        transient: matches!(code, 429 | 502 | 503 | 504),
        redirect: (300..400).contains(&code),
    })
}

async fn next_chunk(
    response: &mut Response,
    timeout: Duration,
    cancelled: &AtomicBool,
    endpoint: &Endpoint,
) -> Result<Option<bytes::Bytes>, Error> {
    let result = cancellable(response.chunk(), timeout, cancelled, endpoint).await?;
    result.map_err(|_| Error::Unreachable {
        origin: endpoint.origin.clone(),
    })
}

async fn read_bounded(
    mut response: Response,
    limit: usize,
    timeout: Duration,
    cancelled: &AtomicBool,
    endpoint: &Endpoint,
) -> Result<Vec<u8>, Error> {
    let mut result = Vec::new();
    while let Some(chunk) = next_chunk(&mut response, timeout, cancelled, endpoint).await? {
        if result
            .len()
            .checked_add(chunk.len())
            .is_none_or(|n| n > limit)
        {
            return Err(Error::ResponseTooLarge);
        }
        result.extend_from_slice(&chunk);
    }
    Ok(result)
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), Error> {
    if cancelled.load(Ordering::Acquire) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn process_sse_line(
    line: &[u8],
    text: &mut String,
    model: &mut Option<String>,
    finish_seen: &mut bool,
    done: &mut bool,
    delta_tx: &SyncSender<String>,
) -> Result<(), Error> {
    let Ok(line) = std::str::from_utf8(line) else {
        return Err(Error::Protocol("chat response was not valid UTF-8"));
    };
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(());
    };
    let data = data.trim();
    if data == "[DONE]" {
        *done = true;
        return Ok(());
    }
    let Ok(chunk) = serde_json::from_str::<Value>(data) else {
        // Matches the .NET client: malformed keep-alives do not terminate generation.
        return Ok(());
    };
    if chunk.get("error").is_some() {
        return Err(Error::Protocol(
            "chat endpoint reported an error while generating",
        ));
    }
    if model.is_none() {
        *model = bounded_string(chunk.get("model"), MAX_METADATA);
    }
    let choices = chunk.get("choices").and_then(Value::as_array);
    if let Some(choice) = choices.and_then(|items| items.first()) {
        if choice.get("finish_reason").is_some_and(|v| !v.is_null()) {
            *finish_seen = true;
        }
        if let Some(delta) = choice.pointer("/delta/content").and_then(Value::as_str) {
            if text
                .len()
                .checked_add(delta.len())
                .is_none_or(|n| n > MAX_CHAT_RESPONSE)
            {
                return Err(Error::ResponseTooLarge);
            }
            text.push_str(delta);
            if !delta.is_empty() && delta_tx.send(delta.to_owned()).is_err() {
                return Err(Error::Cancelled);
            }
        }
    }
    Ok(())
}

fn bounded_string(value: Option<&Value>, max: usize) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| s.len() <= max && !s.chars().any(char::is_control))
        .map(str::to_owned)
}

fn whisper_language_code(reported: &str) -> Option<String> {
    let value = reported.trim().to_ascii_lowercase();
    let code = match value.as_str() {
        "english" => "en",
        "chinese" => "zh",
        "german" => "de",
        "spanish" => "es",
        "russian" => "ru",
        "korean" => "ko",
        "french" => "fr",
        "japanese" => "ja",
        "portuguese" => "pt",
        "turkish" => "tr",
        "polish" => "pl",
        "catalan" => "ca",
        "dutch" => "nl",
        "arabic" => "ar",
        "swedish" => "sv",
        "italian" => "it",
        "indonesian" => "id",
        "hindi" => "hi",
        "finnish" => "fi",
        "vietnamese" => "vi",
        "hebrew" => "he",
        "ukrainian" => "uk",
        "greek" => "el",
        "malay" => "ms",
        "czech" => "cs",
        "romanian" => "ro",
        "danish" => "da",
        "hungarian" => "hu",
        "tamil" => "ta",
        "norwegian" => "no",
        "thai" => "th",
        "urdu" => "ur",
        "croatian" => "hr",
        "bulgarian" => "bg",
        "lithuanian" => "lt",
        "latin" => "la",
        "maori" => "mi",
        "malayalam" => "ml",
        "welsh" => "cy",
        "slovak" => "sk",
        "telugu" => "te",
        "persian" => "fa",
        "latvian" => "lv",
        "bengali" => "bn",
        "serbian" => "sr",
        "azerbaijani" => "az",
        "slovenian" => "sl",
        "kannada" => "kn",
        "estonian" => "et",
        "macedonian" => "mk",
        "breton" => "br",
        "basque" => "eu",
        "icelandic" => "is",
        "armenian" => "hy",
        "nepali" => "ne",
        "mongolian" => "mn",
        "bosnian" => "bs",
        "kazakh" => "kk",
        "albanian" => "sq",
        "swahili" => "sw",
        "galician" => "gl",
        "marathi" => "mr",
        "punjabi" => "pa",
        "sinhala" => "si",
        "khmer" => "km",
        "shona" => "sn",
        "yoruba" => "yo",
        "somali" => "so",
        "afrikaans" => "af",
        "occitan" => "oc",
        "georgian" => "ka",
        "belarusian" => "be",
        "tajik" => "tg",
        "sindhi" => "sd",
        "gujarati" => "gu",
        "amharic" => "am",
        "yiddish" => "yi",
        "lao" => "lo",
        "uzbek" => "uz",
        "faroese" => "fo",
        "haitian creole" => "ht",
        "pashto" => "ps",
        "turkmen" => "tk",
        "nynorsk" => "nn",
        "maltese" => "mt",
        "sanskrit" => "sa",
        "luxembourgish" => "lb",
        "myanmar" => "my",
        "tibetan" => "bo",
        "tagalog" => "tl",
        "malagasy" => "mg",
        "assamese" => "as",
        "tatar" => "tt",
        "hawaiian" => "haw",
        "lingala" => "ln",
        "hausa" => "ha",
        "bashkir" => "ba",
        "javanese" => "jw",
        "sundanese" => "su",
        "cantonese" => "yue",
        _ => {
            if matches!(
                value.as_str(),
                "en" | "zh"
                    | "de"
                    | "es"
                    | "ru"
                    | "ko"
                    | "fr"
                    | "ja"
                    | "pt"
                    | "tr"
                    | "pl"
                    | "ca"
                    | "nl"
                    | "ar"
                    | "sv"
                    | "it"
                    | "id"
                    | "hi"
                    | "fi"
                    | "vi"
                    | "he"
                    | "uk"
                    | "el"
                    | "ms"
                    | "cs"
                    | "ro"
                    | "da"
                    | "hu"
                    | "ta"
                    | "no"
                    | "th"
                    | "ur"
                    | "hr"
                    | "bg"
                    | "lt"
                    | "la"
                    | "mi"
                    | "ml"
                    | "cy"
                    | "sk"
                    | "te"
                    | "fa"
                    | "lv"
                    | "bn"
                    | "sr"
                    | "az"
                    | "sl"
                    | "kn"
                    | "et"
                    | "mk"
                    | "br"
                    | "eu"
                    | "is"
                    | "hy"
                    | "ne"
                    | "mn"
                    | "bs"
                    | "kk"
                    | "sq"
                    | "sw"
                    | "gl"
                    | "mr"
                    | "pa"
                    | "si"
                    | "km"
                    | "sn"
                    | "yo"
                    | "so"
                    | "af"
                    | "oc"
                    | "ka"
                    | "be"
                    | "tg"
                    | "sd"
                    | "gu"
                    | "am"
                    | "yi"
                    | "lo"
                    | "uz"
                    | "fo"
                    | "ht"
                    | "ps"
                    | "tk"
                    | "nn"
                    | "mt"
                    | "sa"
                    | "lb"
                    | "my"
                    | "bo"
                    | "tl"
                    | "mg"
                    | "as"
                    | "tt"
                    | "ln"
                    | "ha"
                    | "ba"
                    | "jw"
                    | "su"
                    | "haw"
                    | "yue"
            ) {
                return Some(value);
            }
            return None;
        }
    };
    Some(code.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::AtomicBool;
    use std::thread;

    fn read_request(stream: TcpStream) -> (String, String) {
        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let mut content_length = 0usize;
        let mut authorization = String::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
                if name.eq_ignore_ascii_case("authorization") {
                    authorization = value.trim().to_owned();
                }
            }
        }
        let mut body = vec![0; content_length];
        reader.read_exact(&mut body).unwrap();
        let path = request_line.split_whitespace().nth(1).unwrap().to_owned();
        (
            path,
            format!("{authorization}\n{}", String::from_utf8_lossy(&body)),
        )
    }

    fn server(response: &'static str) -> (String, thread::JoinHandle<(String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let path = first.split_whitespace().nth(1).unwrap().to_owned();
            let mut content_length = 0usize;
            let mut auth = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        content_length = value.trim().parse().unwrap_or(0);
                    }
                    if name.eq_ignore_ascii_case("authorization") {
                        auth = value.trim().to_owned();
                    }
                }
            }
            let mut body = vec![0; content_length];
            reader.read_exact(&mut body).unwrap();
            stream.write_all(response.as_bytes()).unwrap();
            (path, format!("{auth}\n{}", String::from_utf8_lossy(&body)))
        });
        (address, worker)
    }

    fn sequence_server(responses: Vec<&'static str>) -> (String, thread::JoinHandle<usize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let worker = thread::spawn(move || {
            let mut count = 0;
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = read_request(stream.try_clone().unwrap());
                stream.write_all(response.as_bytes()).unwrap();
                count += 1;
            }
            count
        });
        (address, worker)
    }

    fn client(address: &str, model: &str, key: Option<String>) -> Client {
        Client::new(Endpoint::new(&format!("http://{address}/custom/v1/"), model, key).unwrap())
            .unwrap()
    }

    #[test]
    fn endpoint_rejects_unsafe_addresses_and_keys_before_storage() {
        for invalid in [
            "https://user:pass@example.com/v1",
            "https://example.com/v1?x=y",
            "https://example.com/v1#frag",
            "https:example.com/v1",
            "file:///tmp/x",
        ] {
            assert!(Endpoint::new(invalid, "m", None).is_err(), "{invalid}");
        }
        for key in ["abc\r\nX-Evil: yes", "a b", "a=bX", "é", ""] {
            if key.is_empty() {
                continue;
            }
            let result = Endpoint::new("https://example.com", "m", Some(key.to_owned()));
            assert!(result.is_err(), "accepted unsafe API key: {key:?}");
        }
        let endpoint = Endpoint::new(
            "https://Example.com/base/v1/",
            "m",
            Some("a.b_c-~+/==".into()),
        )
        .unwrap();
        assert_eq!(endpoint.base(), "https://example.com/base");
        assert_eq!(endpoint.origin(), "https://example.com");
        let encoded = Endpoint::new("https://example.com/caf%C3%A9/v1/", "m", None).unwrap();
        assert_eq!(encoded.base(), "https://example.com/caf%C3%A9");
        let rendered = format!("{endpoint:?}");
        assert!(!rendered.contains("a.b_c"));
    }

    #[test]
    fn client_is_sync_for_shared_runtime_ownership() {
        fn assert_sync<T: Sync>() {}
        assert_sync::<Client>();
    }

    #[test]
    fn chat_sse_streams_deltas_and_accepts_v1_alias() {
        let payload = "data: {\"model\":\"served\",\"choices\":[{\"delta\":{\"content\":\"Bonjour\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\" le monde\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let response = Box::leak(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            payload.len(), payload
        ).into_boxed_str());
        let (address, worker) = server(response);
        let client = client(&address, "model-x", None);
        let cancelled = AtomicBool::new(false);
        let mut deltas = Vec::new();
        let result = client
            .chat_with_prompt(
                ChatPrompt {
                    system: Some("Application instructions"),
                    user: "question",
                },
                77,
                Some(0.2),
                Duration::from_secs(3),
                &cancelled,
                |s| deltas.push(s.to_owned()),
            )
            .unwrap();
        assert_eq!(result.text, "Bonjour le monde");
        assert_eq!(result.model.as_deref(), Some("served"));
        assert_eq!(deltas, ["Bonjour", " le monde"]);
        let (path, request) = worker.join().unwrap();
        assert_eq!(path, "/custom/v1/chat/completions");
        assert!(request.contains("\"max_tokens\":77"));
        assert!(request.contains("\"temperature\":0.2"));
        let body: Value = serde_json::from_str(request.split_once('\n').unwrap().1).unwrap();
        assert_eq!(
            body["messages"],
            json!([
                {"role": "system", "content": "Application instructions"},
                {"role": "user", "content": "question"}
            ])
        );
        assert!(request.contains("\"model\":\"model-x\""));
    }

    #[test]
    fn chat_json_fallback_and_incomplete_sse_are_distinguished() {
        let json = r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}],"model":"json-model"}"#;
        let response = Box::leak(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", json.len(), json).into_boxed_str());
        let (address, worker) = server(response);
        let result = client(&address, "", None)
            .chat(
                "p",
                2,
                None,
                Duration::from_secs(3),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        assert_eq!(result.text, "ok");
        assert_eq!(result.model.as_deref(), Some("json-model"));
        worker.join().unwrap();

        let bad = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n";
        let response = Box::leak(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", bad.len(), bad).into_boxed_str());
        let (address, worker) = server(response);
        let error = client(&address, "", None)
            .chat(
                "p",
                2,
                None,
                Duration::from_secs(3),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap_err();
        assert!(matches!(error, Error::Protocol(_)));
        worker.join().unwrap();
    }

    #[test]
    fn transcription_sends_multipart_and_normalizes_language_and_scores() {
        let body = r#"{"text":"  Bonjour  ","language":"French","segments":[{"no_speech_prob":0.8},{"no_speech_prob":0.1}]}"#;
        let response = Box::leak(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).into_boxed_str());
        let (address, worker) = server(response);
        let client = client(&address, "whisper", Some("secret-token".into()));
        let result = client
            .transcribe(
                b"RIFFfake",
                Some("fr"),
                Some("noms"),
                Duration::from_secs(3),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(result.text, "Bonjour");
        assert_eq!(result.language.as_deref(), Some("fr"));
        assert_eq!(result.no_speech_probability, Some(0.1));
        let (path, request) = worker.join().unwrap();
        assert_eq!(path, "/custom/v1/audio/transcriptions");
        assert!(request.contains("Bearer secret-token"));
        assert!(request.contains("name=\"file\"; filename=\"segment.wav\""));
        assert!(request.contains("name=\"response_format\"\r\n\r\nverbose_json"));
        assert!(request.contains("name=\"language\"\r\n\r\nfr"));
    }

    #[test]
    fn transcription_retries_only_transient_statuses() {
        let body = r#"{"text":"hello"}"#;
        let success = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(), body
            )
            .into_boxed_str(),
        );
        let busy = "HTTP/1.1 503 Busy\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (address, worker) = sequence_server(vec![busy, success]);
        let result = client(&address, "m", None)
            .transcribe(
                b"RIFFdata",
                None,
                None,
                Duration::from_secs(3),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(result.text, "hello");
        assert_eq!(worker.join().unwrap(), 2);

        let refusal = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (address, worker) = sequence_server(vec![refusal]);
        let error = client(&address, "m", None)
            .transcribe(
                b"RIFFdata",
                None,
                None,
                Duration::from_secs(3),
                &AtomicBool::new(false),
            )
            .unwrap_err();
        assert!(!error.is_transient());
        assert_eq!(worker.join().unwrap(), 1);
    }

    #[test]
    fn status_errors_hide_keys_and_body_and_refuse_redirects() {
        let response = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 21\r\nConnection: close\r\n\r\nsecret-token details";
        let (address, worker) = server(Box::leak(response.to_owned().into_boxed_str()));
        let http_client = client(&address, "m", Some("secret-token".into()));
        let error = http_client
            .chat(
                "private prompt",
                2,
                None,
                Duration::from_secs(3),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("401"));
        assert!(!message.contains("secret-token"));
        assert!(!message.contains("private prompt"));
        worker.join().unwrap();

        let response = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/stolen\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (address, worker) = server(Box::leak(response.to_owned().into_boxed_str()));
        let error = client(&address, "m", None)
            .chat(
                "p",
                2,
                None,
                Duration::from_secs(3),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap_err();
        assert!(matches!(
            error,
            Error::HttpStatus {
                status: 302,
                redirect: true,
                ..
            }
        ));
        worker.join().unwrap();
    }

    #[test]
    fn cancellation_interrupts_a_stalled_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let cancelled = std::sync::Arc::new(AtomicBool::new(false));
        let signal = cancelled.clone();
        let worker = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = read_request(stream.try_clone().unwrap());
            // Cancel an in-flight request after the peer receives it, even on a busy test host.
            signal.store(true, Ordering::Release);
            thread::sleep(Duration::from_millis(500));
            drop(stream);
        });
        let error = client(&address, "", None)
            .chat("p", 2, None, Duration::from_secs(3), &cancelled, |_| {})
            .unwrap_err();
        assert_eq!(error, Error::Cancelled);
        worker.join().unwrap();
    }

    #[test]
    fn keepalives_do_not_extend_the_total_chat_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(stream.try_clone().unwrap());
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n")
                .unwrap();
            for _ in 0..25 {
                if stream.write_all(b": waiting\n\n").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        });
        let error = client(&address, "", None)
            .chat(
                "p",
                2,
                None,
                Duration::from_millis(150),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap_err();
        assert!(matches!(error, Error::Deadline { .. }));
        worker.join().unwrap();
    }

    #[test]
    fn whisper_language_names_and_codes_match_worker_expectations() {
        assert_eq!(whisper_language_code("French").as_deref(), Some("fr"));
        assert_eq!(whisper_language_code(" yue ").as_deref(), Some("yue"));
        assert_eq!(whisper_language_code("unknown"), None);
    }
}
