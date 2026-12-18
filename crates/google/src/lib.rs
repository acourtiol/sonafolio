//! Blocking, fixed-endpoint Google OAuth and data clients for the desktop app.
//!
//! OAuth tokens and client secrets are never included in `Debug` output or service errors.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{
    StatusCode,
    blocking::{Client as HttpClient, Response},
    header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, LOCATION},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fmt,
    io::{self, Read, Seek, SeekFrom, Write},
    net::{TcpListener, TcpStream},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use url::Url;

mod documents;
pub use documents::{DriveDocument, Picker};
const DOCUMENT_SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
const AUTHORIZATION_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const REVOKE_ENDPOINT: &str = "https://oauth2.googleapis.com/revoke";
const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
const CALENDAR_EVENTS_ENDPOINT: &str =
    "https://www.googleapis.com/calendar/v3/calendars/primary/events";
const DRIVE_FILES_ENDPOINT: &str = "https://www.googleapis.com/drive/v3/files";
const USERINFO_ENDPOINT: &str = "https://openidconnect.googleapis.com/v1/userinfo";
const DRIVE_UPLOAD_ENDPOINT: &str = "https://www.googleapis.com/upload/drive/v3/files";
const CALLBACK_PATH: &str = "/oauth2callback";
const MAX_CALLBACK_BYTES: usize = 8 * 1024;
const MAX_PAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_CALENDAR_WINDOW_BYTES: usize = 64 * 1024 * 1024;
const MAX_CALENDAR_FEED_BYTES: usize = 25 * 1024 * 1024;
const MAX_DESCRIPTION_BYTES: usize = 32 * 1024;
const MAX_EVENT_TEXT_BYTES: usize = 4 * 1024;
const MAX_ATTENDEES: usize = 100;
const MAX_PAGES: usize = 100;
const MAX_EVENTS: usize = 50_000;
pub const MAX_DRIVE_BACKUP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const CALLBACK_SOCKET_TIMEOUT: Duration = Duration::from_secs(1);
const DRIVE_CHUNK_BYTES: usize = 8 * 1024 * 1024;

const CALENDAR_SCOPE: &str = "https://www.googleapis.com/auth/calendar.events.owned.readonly";
const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";
const PROFILE_SCOPE: &str = "openid profile";
const PROFILE_SCOPE_URI: &str = "https://www.googleapis.com/auth/userinfo.profile";
const BACKUP_MIME_TYPE: &str = "application/zip";
const BACKUP_ID_PROPERTY: &str = "sonafolioBackupId";
const AUTOMATIC_NOTEBOOK_PROPERTY: &str = "sonafolioAutomaticNotebookId";
const DRIVE_FILE_FIELDS: &str =
    "id,name,mimeType,size,createdTime,modifiedTime,md5Checksum,appProperties";

/// OAuth permissions are requested independently so Drive access never implies Calendar access.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Scope {
    Calendar,
    Drive,
    Documents,
    Profile,
}

impl Scope {
    fn uri(self) -> &'static str {
        match self {
            Self::Calendar => CALENDAR_SCOPE,
            Self::Drive => DRIVE_SCOPE,
            Self::Documents => DOCUMENT_SCOPE,
            Self::Profile => PROFILE_SCOPE,
        }
    }
}

#[derive(Clone)]
pub struct ClientCredentials {
    client_id: String,
    client_secret: String,
}

impl ClientCredentials {
    pub fn new(client_id: impl Into<String>, client_secret: impl Into<String>) -> Result<Self> {
        let client_id = client_id.into();
        let client_secret = client_secret.into();
        validate_credential(&client_id)?;
        validate_credential(&client_secret)?;
        Ok(Self {
            client_id,
            client_secret,
        })
    }
}

impl fmt::Debug for ClientCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientCredentials")
            .field("client_id", &"[redacted]")
            .field("client_secret", &"[redacted]")
            .finish()
    }
}

/// Access token result. Keep the optional refresh token if a later refresh omits it.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct OAuthTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in_seconds: u64,
    pub expires_at_unix: i64,
    pub scopes: Vec<Scope>,
}

impl fmt::Debug for OAuthTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthTokens")
            .field("access_token", &"[redacted]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[redacted]"),
            )
            .field("expires_in_seconds", &self.expires_in_seconds)
            .field("expires_at_unix", &self.expires_at_unix)
            .field("scopes", &self.scopes)
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Error {
    BuildConfigurationMissing,
    InvalidCredentials,
    InvalidInput(&'static str),
    ClientSetup,
    Cancelled,
    Timeout,
    Callback,
    AuthorizationDenied,
    AdminPolicy,
    ScopeMissing,
    NeedsReconnect,
    HttpStatus { service: &'static str, status: u16 },
    Transport(&'static str),
    ResponseTooLarge,
    Protocol(&'static str),
    Io,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BuildConfigurationMissing => f.write_str(
                "Google OAuth client configuration is missing; configure the desktop client ID and secret.",
            ),
            Self::InvalidCredentials => f.write_str("Google OAuth client credentials are invalid."),
            Self::InvalidInput(message) | Self::Protocol(message) => f.write_str(message),
            Self::ClientSetup => f.write_str("Could not initialize the secure Google HTTP client."),
            Self::Cancelled => f.write_str("Google authorization or request was cancelled."),
            Self::Timeout => f.write_str("Google authorization or request exceeded its time limit."),
            Self::Callback => f.write_str("The Google authorization callback was invalid."),
            Self::AuthorizationDenied => f.write_str("Google authorization was denied."),
            Self::AdminPolicy => f.write_str("Your Google Workspace administrator has blocked this connection."),
            Self::ScopeMissing => f.write_str("Google did not grant the requested permission."),
            Self::NeedsReconnect => f.write_str("Google access expired or was revoked. Reconnect this permission."),
            Self::HttpStatus { service, status } => write!(f, "Google {service} answered HTTP {status}."),
            Self::Transport(service) => write!(f, "Could not reach Google {service}."),
            Self::ResponseTooLarge => f.write_str("Google response exceeded the size limit."),
            Self::Io => f.write_str("Could not complete local Google authorization."),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Stable Google Calendar event instance returned by a complete list operation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CalendarEvent {
    pub id: String,
    pub summary: String,
    /// RFC3339 for timed events; ISO calendar date for all-day events.
    pub start: String,
    /// RFC3339 for timed events; exclusive ISO calendar date for all-day events.
    pub end: String,
    pub all_day: bool,
    pub time_zone: Option<String>,
    pub status: String,
    pub transparency: Option<String>,
    pub description: Option<String>,
    pub join_url: Option<String>,
    pub attendees: Vec<CalendarAttendee>,
    pub recurring_event_id: Option<String>,
    pub original_start_time: Option<String>,
}

/// Current Calendar response and any explicit positive freshness limit.
pub struct CalendarWindow {
    pub events: Vec<CalendarEvent>,
    pub expires_after: Option<Duration>,
}

fn calendar_freshness(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let age = headers
        .get(reqwest::header::AGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or_default();
    let mut limit = None;
    for directive in headers
        .get_all(reqwest::header::CACHE_CONTROL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(','))
    {
        let (name, value) = directive.split_once('=').unwrap_or((directive, ""));
        let name = name.trim();
        if name.eq_ignore_ascii_case("no-cache") || name.eq_ignore_ascii_case("no-store") {
            return Some(Duration::ZERO);
        }
        if name.eq_ignore_ascii_case("max-age")
            && let Ok(seconds) = value.trim().trim_matches('"').parse::<u64>()
        {
            limit = Some(limit.map_or(seconds, |prior: u64| prior.min(seconds)));
        }
    }
    limit.map(|seconds| Duration::from_secs(seconds.saturating_sub(age)))
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CalendarAttendee {
    pub name: Option<String>,
    pub email: Option<String>,
    pub response_status: Option<String>,
    pub is_self: bool,
}

/// Upload metadata for one immutable Sonafolio archive.
pub struct BackupArchive<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub size: u64,
    pub automatic_owner: Option<&'a str>,
}

/// Stable identity and metadata for an immutable app-created Drive backup archive.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DriveBackup {
    pub id: String,
    pub backup_id: String,
    pub name: String,
    pub size: u64,
    pub created_time: String,
    pub modified_time: String,
    pub md5_checksum: Option<String>,
    pub automatic_notebook_id: Option<String>,
}

#[derive(Clone)]
pub struct GoogleClient {
    credentials: ClientCredentials,
    http: HttpClient,
    endpoints: Endpoints,
}

impl fmt::Debug for GoogleClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleClient")
            .field("credentials", &self.credentials)
            .finish_non_exhaustive()
    }
}

impl GoogleClient {
    pub fn new(credentials: ClientCredentials) -> Result<Self> {
        Self::with_endpoints(credentials, Endpoints::google())
    }

    pub fn from_installed_json(json_text: &str) -> Result<Self> {
        let root: Value = serde_json::from_str(json_text).map_err(|_| Error::InvalidCredentials)?;
        let installed = root.get("installed").ok_or(Error::InvalidCredentials)?;
        let client_id = installed
            .get("client_id")
            .and_then(Value::as_str)
            .ok_or(Error::InvalidCredentials)?;
        let client_secret = installed
            .get("client_secret")
            .and_then(Value::as_str)
            .ok_or(Error::InvalidCredentials)?;
        Self::new(ClientCredentials::new(client_id, client_secret)?)
    }

    /// Reads a complete process environment override or the packaged credentials.
    ///
    /// Build variables: `SONAFOLIO_GOOGLE_CLIENT_ID` and
    /// `SONAFOLIO_GOOGLE_CLIENT_SECRET`.
    pub fn from_build_env() -> Result<Self> {
        Self::new(Self::configured_credentials()?)
    }

    /// Checks the selected client configuration without constructing an HTTP client.
    pub fn has_build_credentials() -> bool {
        Self::configured_credentials().is_ok()
    }

    /// Checks the compiled-in client pair, independently of the process environment.
    pub fn has_packaged_credentials() -> bool {
        Self::packaged_credentials().is_ok()
    }

    /// Validates the compiled credentials against the expected release client.
    pub fn has_packaged_client(expected_id: &str) -> bool {
        Self::packaged_credentials().is_ok_and(|credentials| credentials.client_id == expected_id)
    }

    fn packaged_credentials() -> Result<ClientCredentials> {
        let (Some(id), Some(secret)) = (
            option_env!("SONAFOLIO_GOOGLE_CLIENT_ID"),
            option_env!("SONAFOLIO_GOOGLE_CLIENT_SECRET"),
        ) else {
            return Err(Error::BuildConfigurationMissing);
        };
        ClientCredentials::new(id, secret)
    }

    fn configured_credentials() -> Result<ClientCredentials> {
        match (
            std::env::var("SONAFOLIO_GOOGLE_CLIENT_ID"),
            std::env::var("SONAFOLIO_GOOGLE_CLIENT_SECRET"),
        ) {
            (Ok(id), Ok(secret)) if !id.trim().is_empty() && !secret.trim().is_empty() => {
                ClientCredentials::new(id, secret)
            }
            _ => Self::packaged_credentials(),
        }
    }

    fn with_endpoints(credentials: ClientCredentials, endpoints: Endpoints) -> Result<Self> {
        let http = HttpClient::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|_| Error::ClientSetup)?;
        Ok(Self {
            credentials,
            http,
            endpoints,
        })
    }

    /// Creates a bound loopback listener and PKCE request. The caller opens the returned URL,
    /// then calls [`OAuthPending::wait`] on a worker thread.
    pub fn begin_authorization(&self, scope: Scope, timeout: Duration) -> Result<OAuthPending> {
        self.begin_authorization_for_onboarding(scope, timeout, false)
    }

    /// Authorizes one requested feature and optionally requests Google's basic profile name.
    /// The feature grant stays bound to its original scope. Profile access is not retained.
    pub fn begin_authorization_for_onboarding(
        &self,
        scope: Scope,
        timeout: Duration,
        include_profile: bool,
    ) -> Result<OAuthPending> {
        if scope == Scope::Profile {
            return Err(Error::InvalidInput("A feature permission is required."));
        }
        if timeout.is_zero() || timeout > Duration::from_secs(600) {
            return Err(Error::InvalidInput(
                "Google authorization timeout must be 1–600 seconds.",
            ));
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|_| Error::Io)?;
        listener.set_nonblocking(true).map_err(|_| Error::Io)?;
        let port = listener.local_addr().map_err(|_| Error::Io)?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        let state = random_token();
        let verifier = format!("{}{}", random_token(), random_token());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let requested_scope = if include_profile {
            format!("{} {PROFILE_SCOPE}", scope.uri())
        } else {
            scope.uri().to_owned()
        };
        let mut authorization_url = self.endpoints.authorization.clone();
        authorization_url.query_pairs_mut().extend_pairs([
            ("client_id", self.credentials.client_id.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("response_type", "code"),
            ("scope", requested_scope.as_str()),
            ("state", state.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            (
                "access_type",
                if scope == Scope::Documents {
                    "online"
                } else {
                    "offline"
                },
            ),
            ("prompt", "select_account consent"),
            ("include_granted_scopes", "false"),
        ]);
        Ok(OAuthPending {
            listener,
            authorization_url: authorization_url.into(),
            redirect_uri,
            state,
            verifier,
            scope,
            started_at: Instant::now(),
            timeout,
            include_profile,
            client: self.clone(),
        })
    }

    /// Returns Google's displayable account name using this short-lived access token.
    /// Email addresses are neither requested nor returned.
    pub fn user_profile_name(&self, access_token: &str, cancelled: &AtomicBool) -> Result<String> {
        validate_credential(access_token)
            .map_err(|_| Error::InvalidInput("Google returned an invalid profile access token."))?;
        check_cancelled(cancelled)?;
        let response = self
            .http
            .get(self.endpoints.userinfo.clone())
            .header(AUTHORIZATION, format!("Bearer {access_token}"))
            .send()
            .map_err(|_| Error::Transport("Google profile"))?;
        let value = self.json_response(response, "Google profile", 64 * 1024)?;
        check_cancelled(cancelled)?;
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| name.len() <= 512)
            .map(|name| {
                name.chars()
                    .filter(|character| !character.is_control())
                    .take(100)
                    .collect::<String>()
                    .trim()
                    .to_owned()
            })
            .filter(|name| !name.is_empty())
            .ok_or(Error::Protocol("Google did not return a display name."))?;
        Ok(name)
    }

    /// Refreshes a token for the scope associated with its vault entry.
    pub fn refresh(
        &self,
        refresh_token: &str,
        scope: Scope,
        cancelled: &AtomicBool,
    ) -> Result<OAuthTokens> {
        if cancelled.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        if refresh_token.is_empty() || refresh_token.len() > 16 * 1024 {
            return Err(Error::InvalidInput("Google refresh token is invalid."));
        }
        let response = self
            .http
            .post(self.endpoints.token.clone())
            .form(&[
                ("client_id", self.credentials.client_id.as_str()),
                ("client_secret", self.credentials.client_secret.as_str()),
                ("refresh_token", refresh_token),
                ("grant_type", "refresh_token"),
            ])
            .send()
            .map_err(|_| Error::Transport("OAuth"))?;
        self.parse_token_response(response, scope, Some(refresh_token), false)
    }

    /// Revokes access using a form body so the token stays out of URLs and diagnostics.
    pub fn revoke(&self, refresh_token: &str) -> Result<()> {
        if refresh_token.is_empty() || refresh_token.len() > 16 * 1024 {
            return Err(Error::InvalidInput("Google refresh token is invalid."));
        }
        let response = self
            .http
            .post(self.endpoints.revoke.clone())
            .form(&[("token", refresh_token)])
            .send()
            .map_err(|_| Error::Transport("OAuth revocation"))?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        if status == StatusCode::BAD_REQUEST {
            let body = read_bounded(response, 8 * 1024)?;
            if serde_json::from_slice::<Value>(&body)
                .ok()
                .is_some_and(|body| {
                    body.get("error").and_then(Value::as_str) == Some("invalid_token")
                })
            {
                return Ok(());
            }
        }
        Err(Error::HttpStatus {
            service: "OAuth revocation",
            status: status.as_u16(),
        })
    }

    /// Returns a complete read-only primary-calendar window, expanding recurring instances.
    /// Any failed page fails the whole operation, so callers can replace their cache atomically.
    pub fn list_calendar_events(
        &self,
        access_token: &str,
        start: OffsetDateTime,
        end: OffsetDateTime,
        cancelled: &AtomicBool,
    ) -> Result<CalendarWindow> {
        if start >= end {
            return Err(Error::InvalidInput(
                "Calendar window must end after it starts.",
            ));
        }
        if access_token.is_empty() || access_token.len() > 16 * 1024 {
            return Err(Error::InvalidInput("Google access token is invalid."));
        }
        let start = start
            .format(&Rfc3339)
            .map_err(|_| Error::InvalidInput("Calendar window is invalid."))?;
        let end = end
            .format(&Rfc3339)
            .map_err(|_| Error::InvalidInput("Calendar window is invalid."))?;
        let auth = bearer(access_token)?;
        let mut page_token: Option<String> = None;
        let mut events = Vec::new();
        let mut window_bytes = 0usize;
        let mut expires_after = None;
        for _ in 0..MAX_PAGES {
            check_cancelled(cancelled)?;
            let mut request = self
                .http
                .get(self.endpoints.calendar_events.clone())
                .header(AUTHORIZATION, auth.clone())
                .query(&[
                    ("timeMin", start.as_str()),
                    ("timeMax", end.as_str()),
                    ("singleEvents", "true"),
                    ("orderBy", "startTime"),
                    ("showDeleted", "false"),
                    ("maxResults", "2500"),
                    ("fields", "nextPageToken,items(id,summary,start,end,status,transparency,description,hangoutLink,location,conferenceData(entryPoints(entryPointType,uri)),attendees(displayName,email,responseStatus,self),recurringEventId,originalStartTime)"),
                ]);
            if let Some(token) = page_token.as_ref() {
                request = request.query(&[("pageToken", token)]);
            }
            let response = request.send().map_err(|_| Error::Transport("Calendar"))?;
            if let Some(lifetime) = calendar_freshness(response.headers()) {
                expires_after =
                    Some(expires_after.map_or(lifetime, |old: Duration| old.min(lifetime)));
            }
            let value = self.json_response(response, "Calendar", MAX_PAGE_BYTES)?;
            let items = value
                .get("items")
                .and_then(Value::as_array)
                .ok_or(Error::Protocol(
                    "Google Calendar returned an invalid event page.",
                ))?;
            for item in items {
                if let Some(event) = parse_calendar_event(item)? {
                    window_bytes = window_bytes.saturating_add(calendar_event_size(&event));
                    if window_bytes > MAX_CALENDAR_WINDOW_BYTES {
                        return Err(Error::ResponseTooLarge);
                    }
                    events.push(event);
                    if events.len() > MAX_EVENTS {
                        return Err(Error::ResponseTooLarge);
                    }
                }
            }
            page_token = value
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if page_token.is_none() {
                return Ok(CalendarWindow {
                    events,
                    expires_after,
                });
            }
        }
        Err(Error::Protocol(
            "Google Calendar returned too many event pages.",
        ))
    }

    /// Lists appDataFolder archives created by this application.
    pub fn list_drive_backups(
        &self,
        access_token: &str,
        cancelled: &AtomicBool,
    ) -> Result<Vec<DriveBackup>> {
        let auth = bearer(access_token)?;
        let mut page_token: Option<String> = None;
        let mut backups = Vec::new();
        for _ in 0..MAX_PAGES {
            check_cancelled(cancelled)?;
            let mut request = self
                .http
                .get(self.endpoints.drive_files.clone())
                .header(AUTHORIZATION, auth.clone())
                .query(&[
                    ("spaces", "appDataFolder"),
                    ("q", "'appDataFolder' in parents and trashed = false"),
                    ("fields", "nextPageToken,files(id,name,mimeType,size,createdTime,modifiedTime,md5Checksum,appProperties)"),
                    ("pageSize", "100"),
                ]);
            if let Some(token) = page_token.as_ref() {
                request = request.query(&[("pageToken", token)]);
            }
            let response = request.send().map_err(|_| Error::Transport("Drive"))?;
            let value = self.json_response(response, "Drive", MAX_PAGE_BYTES)?;
            let items = value
                .get("files")
                .and_then(Value::as_array)
                .ok_or(Error::Protocol(
                    "Google Drive returned an invalid file page.",
                ))?;
            for item in items {
                if let Some(backup) = parse_drive_backup(item)? {
                    backups.push(backup);
                    if backups.len() > MAX_EVENTS {
                        return Err(Error::ResponseTooLarge);
                    }
                }
            }
            page_token = value
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if page_token.is_none() {
                return Ok(backups);
            }
        }
        Err(Error::Protocol(
            "Google Drive returned too many file pages.",
        ))
    }

    /// Resumably uploads an immutable app-created archive. A stable backup ID is used as an
    /// appProperty so retries return the prior file instead of creating duplicates.
    pub fn upload_drive_backup<R: Read + Seek>(
        &self,
        access_token: &str,
        backup_id: &str,
        name: &str,
        reader: &mut R,
        size: u64,
        cancelled: &AtomicBool,
    ) -> Result<DriveBackup> {
        let archive = BackupArchive {
            id: backup_id,
            name,
            size,
            automatic_owner: None,
        };
        self.upload_backup_archive(access_token, archive, reader, cancelled)
    }

    /// The automatic owner limits retention to copies created for this notebook and library.
    pub fn upload_backup_archive<R: Read + Seek>(
        &self,
        access_token: &str,
        archive: BackupArchive<'_>,
        reader: &mut R,
        cancelled: &AtomicBool,
    ) -> Result<DriveBackup> {
        let BackupArchive {
            id: backup_id,
            name,
            size,
            automatic_owner: automatic_notebook_id,
        } = archive;
        if let Some(owner) = automatic_notebook_id {
            validate_drive_id(owner)?;
        }
        validate_backup_id(backup_id)?;
        validate_backup_name(name)?;
        if size == 0 || size > MAX_DRIVE_BACKUP_BYTES {
            return Err(Error::InvalidInput(
                "Google Drive backup size is outside the supported range.",
            ));
        }
        check_cancelled(cancelled)?;
        if let Some(existing) = self
            .list_drive_backups(access_token, cancelled)?
            .into_iter()
            .find(|backup| {
                backup.backup_id == backup_id
                    && (backup.automatic_notebook_id.is_none()
                        || backup.automatic_notebook_id.as_deref() == automatic_notebook_id)
            })
        {
            return Ok(existing);
        }
        let auth = bearer(access_token)?;
        let mut app_properties = serde_json::Map::new();
        app_properties.insert(BACKUP_ID_PROPERTY.into(), Value::String(backup_id.into()));
        if let Some(notebook_id) = automatic_notebook_id {
            app_properties.insert(
                AUTOMATIC_NOTEBOOK_PROPERTY.into(),
                Value::String(notebook_id.into()),
            );
        }
        let response = self
            .http
            .post(self.endpoints.drive_upload.clone())
            .query(&[("uploadType", "resumable"), ("fields", DRIVE_FILE_FIELDS)])
            .header(AUTHORIZATION, auth.clone())
            .header(CONTENT_TYPE, "application/json; charset=utf-8")
            .header("X-Upload-Content-Type", BACKUP_MIME_TYPE)
            .header("X-Upload-Content-Length", size.to_string())
            .json(&json!({
                "name": name,
                "mimeType": BACKUP_MIME_TYPE,
                "parents": ["appDataFolder"],
                "appProperties": app_properties,
            }))
            .send()
            .map_err(|_| Error::Transport("Drive"))?;
        if !response.status().is_success() {
            if response.status() == StatusCode::UNAUTHORIZED {
                return Err(Error::NeedsReconnect);
            }
            return Err(Error::HttpStatus {
                service: "Drive",
                status: response.status().as_u16(),
            });
        }
        let session_url = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or(Error::Protocol("Google Drive omitted the upload session."))?
            .to_owned();
        validate_upload_session(&session_url, &self.endpoints.google_origin)?;
        self.upload_session(reader, size, backup_id, &auth, &session_url, cancelled)
    }

    /// Permanently deletes an earlier automatic backup in appDataFolder.
    /// Requires the server metadata proving it is an automatic copy of this notebook.
    pub fn delete_automatic_drive_backup(
        &self,
        access_token: &str,
        backup: &DriveBackup,
        notebook_id: &str,
        cancelled: &AtomicBool,
    ) -> Result<()> {
        validate_drive_id(&backup.id)?;
        validate_drive_id(notebook_id)?;
        if backup.automatic_notebook_id.as_deref() != Some(notebook_id) {
            return Err(Error::InvalidInput(
                "Only this notebook's automatic backups can be deleted.",
            ));
        }
        check_cancelled(cancelled)?;
        let url = self
            .endpoints
            .drive_files
            .join(&format!("files/{}", backup.id))
            .map_err(|_| Error::InvalidInput("Invalid Google Drive file ID."))?;
        let response = self
            .http
            .delete(url)
            .header(AUTHORIZATION, bearer(access_token)?)
            .send()
            .map_err(|_| Error::Transport("Drive"))?;
        if response.status().is_success() || response.status() == StatusCode::NOT_FOUND {
            return Ok(());
        }
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(Error::NeedsReconnect);
        }
        Err(Error::HttpStatus {
            service: "Drive",
            status: response.status().as_u16(),
        })
    }

    fn upload_session<R: Read + Seek>(
        &self,
        reader: &mut R,
        size: u64,
        backup_id: &str,
        auth: &reqwest::header::HeaderValue,
        session_url: &str,
        cancelled: &AtomicBool,
    ) -> Result<DriveBackup> {
        let mut offset = 0u64;
        let mut retries = 0;
        loop {
            check_cancelled(cancelled)?;
            if offset >= size {
                return Err(Error::Protocol(
                    "Google Drive ended an upload without a file result.",
                ));
            }
            let count = ((size - offset).min(DRIVE_CHUNK_BYTES as u64)) as usize;
            reader
                .seek(SeekFrom::Start(offset))
                .map_err(|_| Error::Io)?;
            let mut chunk = vec![0; count];
            reader.read_exact(&mut chunk).map_err(|_| Error::Io)?;
            let end = offset + count as u64 - 1;
            let response = self
                .http
                .put(session_url)
                .header(AUTHORIZATION, auth.clone())
                .header(CONTENT_TYPE, BACKUP_MIME_TYPE)
                .header(CONTENT_LENGTH, count.to_string())
                .header(CONTENT_RANGE, format!("bytes {offset}-{end}/{size}"))
                .body(chunk)
                .send();
            let response = match response {
                Ok(response) if !response.status().is_server_error() => response,
                _ => {
                    let recovered = loop {
                        check_cancelled(cancelled)?;
                        if retries >= 3 {
                            return Err(Error::Transport("Drive"));
                        }
                        retries += 1;
                        for _ in 0..(5 << (retries - 1)) {
                            check_cancelled(cancelled)?;
                            std::thread::sleep(POLL_INTERVAL);
                        }
                        check_cancelled(cancelled)?;
                        match self.query_upload_session(session_url, auth, size) {
                            Err(Error::Transport(_)) => continue,
                            Err(Error::HttpStatus { status, .. })
                                if (500..600).contains(&status) =>
                            {
                                continue;
                            }
                            result => break result?,
                        }
                    };
                    match recovered {
                        UploadSessionState::Complete(value) => {
                            let backup = parse_drive_backup(&value)?.ok_or(Error::Protocol(
                                "Google Drive returned invalid backup metadata.",
                            ))?;
                            if backup.backup_id != backup_id {
                                return Err(Error::Protocol(
                                    "Google Drive returned a different backup identity.",
                                ));
                            }
                            return Ok(backup);
                        }
                        UploadSessionState::Incomplete(acknowledged) => {
                            if acknowledged > offset {
                                retries = 0;
                            }
                            offset = acknowledged;
                            continue;
                        }
                    }
                }
            };
            let status = response.status();
            if status == StatusCode::PERMANENT_REDIRECT {
                let acknowledged = parse_upload_range(response.headers().get("Range"), size)?;
                if acknowledged <= offset {
                    retries += 1;
                    if retries > 3 {
                        return Err(Error::Protocol("Google Drive made no upload progress."));
                    }
                } else {
                    retries = 0;
                }
                offset = acknowledged;
                continue;
            }
            if status == StatusCode::UNAUTHORIZED {
                return Err(Error::NeedsReconnect);
            }
            if !status.is_success() {
                return Err(Error::HttpStatus {
                    service: "Drive",
                    status: status.as_u16(),
                });
            }
            let value = self.json_response(response, "Drive", 64 * 1024)?;
            let backup = parse_drive_backup(&value)?.ok_or(Error::Protocol(
                "Google Drive returned invalid backup metadata.",
            ))?;
            if backup.backup_id != backup_id {
                return Err(Error::Protocol(
                    "Google Drive returned a different backup identity.",
                ));
            }
            return Ok(backup);
        }
    }

    fn query_upload_session(
        &self,
        session_url: &str,
        auth: &reqwest::header::HeaderValue,
        size: u64,
    ) -> Result<UploadSessionState> {
        let response = self
            .http
            .put(session_url)
            .header(AUTHORIZATION, auth.clone())
            .header(CONTENT_LENGTH, 0)
            .header(CONTENT_RANGE, format!("bytes */{size}"))
            .body(Vec::new())
            .send()
            .map_err(|_| Error::Transport("Drive"))?;
        if response.status() == StatusCode::PERMANENT_REDIRECT {
            return Ok(UploadSessionState::Incomplete(parse_upload_range(
                response.headers().get("Range"),
                size,
            )?));
        }
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(Error::NeedsReconnect);
        }
        if !response.status().is_success() {
            return Err(Error::HttpStatus {
                service: "Drive",
                status: response.status().as_u16(),
            });
        }
        let value = self.json_response(response, "Drive", 64 * 1024)?;
        Ok(UploadSessionState::Complete(value))
    }

    /// Streams an appDataFolder backup in bounded range requests. Callers should write to a
    /// temporary file and publish it only after this method returns the complete byte count.
    pub fn download_drive_backup<W: Write>(
        &self,
        access_token: &str,
        file_id: &str,
        writer: &mut W,
        cancelled: &AtomicBool,
    ) -> Result<u64> {
        validate_drive_id(file_id)?;
        let auth = bearer(access_token)?;
        let mut metadata_url = self.endpoints.drive_files.clone();
        metadata_url
            .path_segments_mut()
            .map_err(|_| Error::Protocol("Google Drive URL is invalid."))?
            .push(file_id);
        let metadata_response = self
            .http
            .get(metadata_url)
            .header(AUTHORIZATION, auth.clone())
            .query(&[("fields", DRIVE_FILE_FIELDS)])
            .send()
            .map_err(|_| Error::Transport("Drive"))?;
        let metadata = self.json_response(metadata_response, "Drive", 64 * 1024)?;
        let backup = parse_drive_backup(&metadata)?.ok_or(Error::Protocol(
            "Google Drive file is not an app-created backup.",
        ))?;
        let size = backup.size;
        let mut media_url = self.endpoints.drive_files.clone();
        media_url
            .path_segments_mut()
            .map_err(|_| Error::Protocol("Google Drive URL is invalid."))?
            .push(file_id);
        media_url.query_pairs_mut().append_pair("alt", "media");
        let mut offset = 0u64;
        while offset < size {
            check_cancelled(cancelled)?;
            let end = (offset + DRIVE_CHUNK_BYTES as u64 - 1).min(size - 1);
            let response = self
                .http
                .get(media_url.clone())
                .header(AUTHORIZATION, auth.clone())
                .header(reqwest::header::RANGE, format!("bytes={offset}-{end}"))
                .send()
                .map_err(|_| Error::Transport("Drive"))?;
            if response.status() == StatusCode::UNAUTHORIZED {
                return Err(Error::NeedsReconnect);
            }
            if response.status() != StatusCode::PARTIAL_CONTENT {
                return Err(Error::HttpStatus {
                    service: "Drive",
                    status: response.status().as_u16(),
                });
            }
            let actual_range = response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let mut chunk = Vec::with_capacity((end - offset + 1) as usize);
            response
                .take(end - offset + 2)
                .read_to_end(&mut chunk)
                .map_err(|_| Error::Transport("Drive"))?;
            let expected_range = format!("bytes {offset}-{end}/{size}");
            if actual_range.as_deref() != Some(expected_range.as_str())
                || chunk.len() as u64 != end - offset + 1
            {
                return Err(Error::Protocol(
                    "Google Drive returned an incomplete backup chunk.",
                ));
            }
            check_cancelled(cancelled)?;
            writer.write_all(&chunk).map_err(|_| Error::Io)?;
            offset = end + 1;
        }
        Ok(offset)
    }

    fn parse_token_response(
        &self,
        response: Response,
        required_scope: Scope,
        refresh_token: Option<&str>,
        include_profile: bool,
    ) -> Result<OAuthTokens> {
        let value = self.json_response(response, "OAuth", 64 * 1024)?;
        let access_token = value
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= 16 * 1024)
            .ok_or(Error::Protocol(
                "Google OAuth returned an invalid access token.",
            ))?
            .to_owned();
        let expires_in_seconds = value
            .get("expires_in")
            .and_then(Value::as_u64)
            .filter(|value| (1..=86_400).contains(value))
            .ok_or(Error::Protocol(
                "Google OAuth returned an invalid token lifetime.",
            ))?;
        let granted: Vec<_> = match value.get("scope") {
            Some(Value::String(scope_text)) => scope_text
                .split_ascii_whitespace()
                .filter_map(|scope| match scope {
                    CALENDAR_SCOPE => Some(Scope::Calendar),
                    DOCUMENT_SCOPE => Some(Scope::Documents),
                    DRIVE_SCOPE | "https://www.googleapis.com/auth/drive.appfolder" => {
                        Some(Scope::Drive)
                    }
                    "profile" | PROFILE_SCOPE_URI if include_profile => Some(Scope::Profile),
                    _ => None,
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            // RFC 6749 permits omission when the granted scope is unchanged. A
            // refresh token is already bound to this scope-specific vault entry.
            None if refresh_token.is_some() => {
                if include_profile {
                    vec![required_scope, Scope::Profile]
                } else {
                    vec![required_scope]
                }
            }
            _ => return Err(Error::Protocol("Google OAuth omitted the granted scopes.")),
        };
        if !granted.contains(&required_scope) {
            return Err(Error::ScopeMissing);
        }
        let refresh_token = value
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= 16 * 1024)
            .map(str::to_owned)
            .or_else(|| refresh_token.map(str::to_owned));
        let expires_at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Protocol("System clock is invalid."))?
            .as_secs()
            .saturating_add(expires_in_seconds) as i64;
        Ok(OAuthTokens {
            access_token,
            refresh_token,
            expires_in_seconds,
            expires_at_unix,
            scopes: granted,
        })
    }

    fn json_response(
        &self,
        response: Response,
        service: &'static str,
        limit: usize,
    ) -> Result<Value> {
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            return Err(Error::NeedsReconnect);
        }
        let body = read_bounded(response, limit)?;
        if !status.is_success() {
            if service == "OAuth" {
                let oauth_error = serde_json::from_slice::<Value>(&body)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("error")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    });
                match oauth_error.as_deref() {
                    Some("invalid_grant") => return Err(Error::NeedsReconnect),
                    Some("admin_policy_enforced") => return Err(Error::AdminPolicy),
                    _ => {}
                }
            }
            return Err(Error::HttpStatus {
                service,
                status: status.as_u16(),
            });
        }
        serde_json::from_slice(&body).map_err(|_| Error::Protocol("Google returned invalid JSON."))
    }
}

pub struct OAuthPending {
    listener: TcpListener,
    authorization_url: String,
    redirect_uri: String,
    state: String,
    verifier: String,
    scope: Scope,
    started_at: Instant,
    timeout: Duration,
    include_profile: bool,
    client: GoogleClient,
}

impl fmt::Debug for OAuthPending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthPending")
            .field("authorization_url", &"[redacted]")
            .field("redirect_uri", &self.redirect_uri)
            .field("scope", &self.scope)
            .field("include_profile", &self.include_profile)
            .finish_non_exhaustive()
    }
}

impl OAuthPending {
    pub fn authorization_url(&self) -> &str {
        &self.authorization_url
    }

    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    pub fn wait(self, cancelled: &AtomicBool) -> Result<OAuthTokens> {
        let code = self.wait_for_callback(cancelled)?;
        let response = self
            .client
            .http
            .post(self.client.endpoints.token.clone())
            .form(&[
                ("client_id", self.client.credentials.client_id.as_str()),
                (
                    "client_secret",
                    self.client.credentials.client_secret.as_str(),
                ),
                ("code", code.as_str()),
                ("code_verifier", self.verifier.as_str()),
                ("grant_type", "authorization_code"),
                ("redirect_uri", self.redirect_uri.as_str()),
            ])
            .send()
            .map_err(|_| Error::Transport("OAuth"))?;
        let tokens =
            self.client
                .parse_token_response(response, self.scope, None, self.include_profile)?;
        Ok(tokens)
    }

    fn wait_for_callback(&self, cancelled: &AtomicBool) -> Result<String> {
        loop {
            check_cancelled(cancelled)?;
            if self.started_at.elapsed() >= self.timeout {
                return Err(Error::Timeout);
            }
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(true).map_err(|_| Error::Io)?;
                    let result = read_callback(
                        &mut stream,
                        &self.redirect_uri,
                        &self.state,
                        cancelled,
                        self.started_at,
                        self.timeout,
                        Instant::now() + CALLBACK_SOCKET_TIMEOUT,
                    );
                    match result {
                        Ok(code) => {
                            let _ = write_callback_response(
                                &mut stream,
                                200,
                                "Authorization received. Return to Sonafolio to finish connecting.",
                            );
                            return Ok(code);
                        }
                        Err(error @ Error::AuthorizationDenied)
                        | Err(error @ Error::AdminPolicy)
                        | Err(error @ Error::Cancelled)
                        | Err(error @ Error::Timeout) => {
                            let _ = write_callback_response(
                                &mut stream,
                                200,
                                "Authorization ended. Return to Sonafolio.",
                            );
                            return Err(error);
                        }
                        Err(_) => {
                            let _ = write_callback_response(
                                &mut stream,
                                400,
                                "Authorization could not be completed.",
                            );
                            // A local request with the wrong state must not consume the callback.
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(POLL_INTERVAL);
                }
                Err(_) => return Err(Error::Io),
            }
        }
    }
}

#[derive(Clone)]
struct Endpoints {
    authorization: Url,
    token: Url,
    revoke: Url,
    calendar_events: Url,
    drive_files: Url,
    drive_upload: Url,
    userinfo: Url,
    google_origin: String,
}

impl Endpoints {
    fn google() -> Self {
        Self {
            authorization: Url::parse(AUTHORIZATION_ENDPOINT).expect("fixed Google URL"),
            token: Url::parse(TOKEN_ENDPOINT).expect("fixed Google URL"),
            revoke: Url::parse(REVOKE_ENDPOINT).expect("fixed Google URL"),
            calendar_events: Url::parse(CALENDAR_EVENTS_ENDPOINT).expect("fixed Google URL"),
            drive_files: Url::parse(DRIVE_FILES_ENDPOINT).expect("fixed Google URL"),
            drive_upload: Url::parse(DRIVE_UPLOAD_ENDPOINT).expect("fixed Google URL"),
            userinfo: Url::parse(USERINFO_ENDPOINT).expect("fixed Google URL"),
            google_origin: "https://www.googleapis.com".into(),
        }
    }
}

enum UploadSessionState {
    Incomplete(u64),
    Complete(Value),
}

fn parse_drive_backup(value: &Value) -> Result<Option<DriveBackup>> {
    let properties = match value.get("appProperties").and_then(Value::as_object) {
        Some(properties) => properties,
        None => return Ok(None),
    };
    let backup_id = match properties.get(BACKUP_ID_PROPERTY).and_then(Value::as_str) {
        Some(value) => value,
        None => return Ok(None),
    };
    validate_backup_id(backup_id)?;
    if value.get("mimeType").and_then(Value::as_str) != Some(BACKUP_MIME_TYPE) {
        return Ok(None);
    }
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .ok_or(Error::Protocol(
            "Google Drive returned a file without an ID.",
        ))?;
    validate_drive_id(id)?;
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .ok_or(Error::Protocol(
            "Google Drive returned a file without a name.",
        ))?;
    validate_backup_name(name)?;
    let size = value
        .get("size")
        .and_then(|value| {
            value
                .as_str()
                .and_then(|value| value.parse::<u64>().ok())
                .or_else(|| value.as_u64())
        })
        .filter(|value| *value > 0 && *value <= MAX_DRIVE_BACKUP_BYTES)
        .ok_or(Error::Protocol(
            "Google Drive returned an invalid backup size.",
        ))?;
    let created_time = value
        .get("createdTime")
        .and_then(Value::as_str)
        .filter(|value| value.len() <= 128)
        .ok_or(Error::Protocol(
            "Google Drive returned an invalid creation time.",
        ))?;
    let modified_time = value
        .get("modifiedTime")
        .and_then(Value::as_str)
        .filter(|value| value.len() <= 128)
        .ok_or(Error::Protocol(
            "Google Drive returned an invalid modification time.",
        ))?;
    let md5_checksum = value
        .get("md5Checksum")
        .and_then(Value::as_str)
        .filter(|value| value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_owned);
    Ok(Some(DriveBackup {
        id: id.to_owned(),
        backup_id: backup_id.to_owned(),
        name: name.to_owned(),
        size,
        created_time: created_time.to_owned(),
        modified_time: modified_time.to_owned(),
        md5_checksum,
        automatic_notebook_id: properties
            .get(AUTOMATIC_NOTEBOOK_PROPERTY)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= 128)
            .map(str::to_owned),
    }))
}

fn validate_backup_id(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(Error::InvalidInput("Backup identity is invalid."));
    }
    Ok(())
}

fn validate_drive_id(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 256
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(Error::InvalidInput(
            "Google Drive file identity is invalid.",
        ));
    }
    Ok(())
}

fn validate_backup_name(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 255
        || !value.ends_with(".zip")
        || value == ".zip"
        || value
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\' | ':' | '\0'))
    {
        return Err(Error::InvalidInput("Backup filename is invalid."));
    }
    Ok(())
}

fn parse_upload_range(value: Option<&reqwest::header::HeaderValue>, total: u64) -> Result<u64> {
    let Some(value) = value.and_then(|value| value.to_str().ok()) else {
        return Ok(0);
    };
    let range = value.strip_prefix("bytes=0-").ok_or(Error::Protocol(
        "Google Drive returned an invalid upload range.",
    ))?;
    let last = range
        .parse::<u64>()
        .map_err(|_| Error::Protocol("Google Drive returned an invalid upload range."))?;
    let next = last
        .checked_add(1)
        .filter(|next| *next <= total)
        .ok_or(Error::Protocol(
            "Google Drive returned an invalid upload range.",
        ))?;
    Ok(next)
}

fn validate_upload_session(value: &str, expected_origin: &str) -> Result<()> {
    let url = Url::parse(value)
        .map_err(|_| Error::Protocol("Google Drive returned an invalid upload session."))?;
    if url.origin().ascii_serialization() != expected_origin
        || url.path() != "/upload/drive/v3/files"
        || url
            .query()
            .is_none_or(|query| query.is_empty() || query.len() > 4096)
        || url.username() != ""
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Protocol(
            "Google Drive returned an invalid upload session.",
        ));
    }
    Ok(())
}

/// Validates a Google Calendar secret iCalendar URL without including the URL in errors.
pub fn validate_calendar_feed_url(secret_url: &str) -> Result<()> {
    if secret_url.len() > 4096 {
        return Err(Error::InvalidInput("Google Calendar feed URL is invalid."));
    }
    let url = Url::parse(secret_url)
        .map_err(|_| Error::InvalidInput("Google Calendar feed URL is invalid."))?;
    if url.scheme() != "https"
        || url.host_str() != Some("calendar.google.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::InvalidInput("Google Calendar feed URL is invalid."));
    }
    let segments: Vec<_> = url
        .path_segments()
        .ok_or(Error::InvalidInput("Google Calendar feed URL is invalid."))?
        .collect();
    if segments.len() != 5
        || segments[0] != "calendar"
        || segments[1] != "ical"
        || segments[4] != "basic.ics"
        || !valid_encoded_path_segment(segments[2], 512)
    {
        return Err(Error::InvalidInput("Google Calendar feed URL is invalid."));
    }
    let valid_key = if segments[3] == "public" {
        true
    } else if let Some(key) = segments[3].strip_prefix("private-") {
        valid_encoded_path_segment(key, 512)
    } else {
        false
    };
    if !valid_key {
        return Err(Error::InvalidInput("Google Calendar feed URL is invalid."));
    }
    Ok(())
}

fn valid_encoded_path_segment(value: &str, max_bytes: usize) -> bool {
    if value.is_empty() || value.len() > max_bytes {
        return false;
    }
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return false;
            }
            let Some(high) = (bytes[index + 1] as char).to_digit(16) else {
                return false;
            };
            let Some(low) = (bytes[index + 2] as char).to_digit(16) else {
                return false;
            };
            index += 3;
            ((high << 4) | low) as u8
        } else {
            index += 1;
            bytes[index - 1]
        };
        if byte == b'/' || byte == b'\\' || byte.is_ascii_control() {
            return false;
        }
        decoded.push(byte);
    }
    if decoded == b"." || decoded == b".." {
        return false;
    }
    std::str::from_utf8(&decoded).is_ok()
}

/// Downloads a validated Google Calendar iCalendar feed without OAuth.
pub fn fetch_calendar_feed(secret_url: &str, cancelled: &AtomicBool) -> Result<Vec<u8>> {
    validate_calendar_feed_url(secret_url)?;
    let client = HttpClient::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|_| Error::ClientSetup)?;
    let url = Url::parse(secret_url)
        .map_err(|_| Error::InvalidInput("Google Calendar feed URL is invalid."))?;
    fetch_calendar_feed_with_client(&client, &url, cancelled)
}

fn fetch_calendar_feed_with_client(
    client: &HttpClient,
    url: &Url,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>> {
    check_cancelled(cancelled)?;
    let mut response = client
        .get(url.clone())
        .header(reqwest::header::ACCEPT, "text/calendar")
        .send()
        .map_err(|_| Error::Transport("Calendar"))?;
    if response.status() == StatusCode::UNAUTHORIZED || response.status() == StatusCode::FORBIDDEN {
        return Err(Error::NeedsReconnect);
    }
    if response.status() != StatusCode::OK {
        return Err(Error::HttpStatus {
            service: "Calendar",
            status: response.status().as_u16(),
        });
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_CALENDAR_FEED_BYTES as u64)
    {
        return Err(Error::ResponseTooLarge);
    }
    let mut body = Vec::with_capacity(
        response
            .content_length()
            .unwrap_or(0)
            .min(MAX_CALENDAR_FEED_BYTES as u64) as usize,
    );
    let mut buffer = [0; 64 * 1024];
    loop {
        check_cancelled(cancelled)?;
        let read = response
            .read(&mut buffer)
            .map_err(|_| Error::Transport("Calendar"))?;
        if read == 0 {
            return Ok(body);
        }
        if body.len().saturating_add(read) > MAX_CALENDAR_FEED_BYTES {
            return Err(Error::ResponseTooLarge);
        }
        body.extend_from_slice(&buffer[..read]);
    }
}

fn validate_credential(value: &str) -> Result<()> {
    if value.trim().is_empty()
        || value.len() > 2048
        || value.chars().any(|character| character.is_control())
    {
        return Err(Error::InvalidCredentials);
    }
    Ok(())
}

fn random_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Acquire) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn bearer(token: &str) -> Result<reqwest::header::HeaderValue> {
    if token.is_empty() || token.len() > 16 * 1024 || token.chars().any(char::is_control) {
        return Err(Error::InvalidInput("Google access token is invalid."));
    }
    reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| Error::InvalidInput("Google access token is invalid."))
}

fn read_bounded(response: Response, limit: usize) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(Error::ResponseTooLarge);
    }
    let mut body =
        Vec::with_capacity(response.content_length().unwrap_or(0).min(limit as u64) as usize);
    response
        .take(limit as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|_| Error::Transport("API"))?;
    if body.len() > limit {
        return Err(Error::ResponseTooLarge);
    }
    Ok(body)
}

fn read_callback(
    stream: &mut TcpStream,
    redirect_uri: &str,
    expected_state: &str,
    cancelled: &AtomicBool,
    started_at: Instant,
    timeout: Duration,
    socket_deadline: Instant,
) -> Result<String> {
    let mut request = Vec::with_capacity(1024);
    let mut buffer = [0u8; 1024];
    loop {
        check_cancelled(cancelled)?;
        if started_at.elapsed() >= timeout {
            return Err(Error::Timeout);
        }
        if Instant::now() >= socket_deadline {
            return Err(Error::Callback);
        }
        if request.len() >= MAX_CALLBACK_BYTES {
            return Err(Error::Callback);
        }
        match stream.read(&mut buffer) {
            Ok(0) => return Err(Error::Callback),
            Ok(read) => {
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL_INTERVAL),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(Error::Callback),
        }
    }
    let text = std::str::from_utf8(&request).map_err(|_| Error::Callback)?;
    let request_line = text.lines().next().ok_or(Error::Callback)?;
    let mut parts = request_line.split_ascii_whitespace();
    if parts.next() != Some("GET") {
        return Err(Error::Callback);
    }
    let target = parts.next().ok_or(Error::Callback)?;
    if parts.next().is_none() || !target.starts_with('/') {
        return Err(Error::Callback);
    }
    let mut callback = Url::parse(redirect_uri).map_err(|_| Error::Callback)?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    callback.set_path(path);
    callback.set_query((!query.is_empty()).then_some(query));
    if callback.path() != CALLBACK_PATH {
        return Err(Error::Callback);
    }
    let mut state = None;
    let mut code = None;
    let mut oauth_error = None;
    for (key, value) in callback.query_pairs() {
        let slot = match key.as_ref() {
            "state" => &mut state,
            "code" => &mut code,
            "error" => &mut oauth_error,
            _ => continue,
        };
        if slot.replace(value.into_owned()).is_some() {
            return Err(Error::Callback);
        }
    }
    if state.as_deref() != Some(expected_state) {
        return Err(Error::Callback);
    }
    if let Some(oauth_error) = oauth_error {
        return Err(match oauth_error.as_str() {
            "admin_policy_enforced" => Error::AdminPolicy,
            _ => Error::AuthorizationDenied,
        });
    }
    code.filter(|value| !value.is_empty() && value.len() <= 4096)
        .ok_or(Error::Callback)
}

fn write_callback_response(stream: &mut TcpStream, status: u16, message: &str) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let body =
        format!("<!doctype html><meta charset=utf-8><title>Sonafolio</title><p>{message}</p>");
    write!(
        stream,
        "HTTP/1.1 {status} {}\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
        if status == 200 { "OK" } else { "Bad Request" },
        body.len(),
        body
    )
}

fn parse_calendar_event(value: &Value) -> Result<Option<CalendarEvent>> {
    let status = value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("confirmed");
    if status == "cancelled" {
        return Ok(None);
    }
    let attendees = value
        .get("attendees")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(MAX_ATTENDEES)
                .filter_map(|item| {
                    let value = item.as_object()?;
                    Some(CalendarAttendee {
                        name: bounded_optional(
                            value.get("displayName").and_then(Value::as_str),
                            512,
                        ),
                        email: bounded_optional(value.get("email").and_then(Value::as_str), 512),
                        response_status: bounded_optional(
                            value.get("responseStatus").and_then(Value::as_str),
                            64,
                        ),
                        is_self: value.get("self").and_then(Value::as_bool).unwrap_or(false),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if attendees
        .iter()
        .any(|attendee| attendee.is_self && attendee.response_status.as_deref() == Some("declined"))
    {
        return Ok(None);
    }
    let id = bounded_optional(value.get("id").and_then(Value::as_str), 512)
        .filter(|value| !value.is_empty())
        .ok_or(Error::Protocol(
            "Google Calendar returned an event without an ID.",
        ))?;
    let start = value
        .get("start")
        .and_then(|start| start.get("dateTime").or_else(|| start.get("date")))
        .and_then(Value::as_str)
        .ok_or(Error::Protocol(
            "Google Calendar returned an event without a start time.",
        ))?;
    let end = value
        .get("end")
        .and_then(|end| end.get("dateTime").or_else(|| end.get("date")))
        .and_then(Value::as_str)
        .ok_or(Error::Protocol(
            "Google Calendar returned an event without an end time.",
        ))?;
    let all_day = value
        .get("start")
        .and_then(|start| start.get("date"))
        .is_some();
    let time_zone = value
        .get("start")
        .and_then(|start| start.get("timeZone"))
        .or_else(|| value.get("end").and_then(|end| end.get("timeZone")))
        .and_then(Value::as_str)
        .and_then(|value| bounded_optional(Some(value), 128));
    let original_start_time = value
        .get("originalStartTime")
        .and_then(|time| time.get("dateTime").or_else(|| time.get("date")))
        .and_then(Value::as_str)
        .and_then(|value| bounded_optional(Some(value), 128));
    Ok(Some(CalendarEvent {
        id,
        summary: bounded_optional(
            value.get("summary").and_then(Value::as_str),
            MAX_EVENT_TEXT_BYTES,
        )
        .unwrap_or_default(),
        start: truncate_utf8(start, 128).to_owned(),
        end: truncate_utf8(end, 128).to_owned(),
        all_day,
        time_zone,
        status: truncate_utf8(status, 64).to_owned(),
        transparency: bounded_optional(value.get("transparency").and_then(Value::as_str), 64),
        description: bounded_optional(
            value.get("description").and_then(Value::as_str),
            MAX_DESCRIPTION_BYTES,
        ),
        join_url: bounded_optional(
            value
                .get("hangoutLink")
                .and_then(Value::as_str)
                .or_else(|| {
                    value
                        .pointer("/conferenceData/entryPoints")?
                        .as_array()?
                        .iter()
                        .find(|p| p["entryPointType"] == "video")?
                        .get("uri")?
                        .as_str()
                })
                .or_else(|| {
                    value
                        .get("location")?
                        .as_str()
                        .filter(|s| s.contains("https://"))
                }),
            4096,
        ),
        attendees,
        recurring_event_id: bounded_optional(
            value.get("recurringEventId").and_then(Value::as_str),
            512,
        ),
        original_start_time,
    }))
}

fn bounded_optional(value: Option<&str>, limit: usize) -> Option<String> {
    value.map(|value| truncate_utf8(value, limit).to_owned())
}

fn calendar_event_size(event: &CalendarEvent) -> usize {
    event.id.len()
        + event.summary.len()
        + event.start.len()
        + event.end.len()
        + event.time_zone.as_ref().map_or(0, String::len)
        + event.description.as_ref().map_or(0, String::len)
        + event.join_url.as_ref().map_or(0, String::len)
        + event
            .attendees
            .iter()
            .map(|attendee| {
                attendee.name.as_ref().map_or(0, String::len)
                    + attendee.email.as_ref().map_or(0, String::len)
                    + attendee.response_status.as_ref().map_or(0, String::len)
            })
            .sum::<usize>()
}

fn truncate_utf8(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

#[cfg(test)]
mod tests;
