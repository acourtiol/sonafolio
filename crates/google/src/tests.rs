use super::*;
use std::{collections::HashMap, net::SocketAddr, sync::Arc};

fn test_server() -> (TcpListener, GoogleClient, String) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let endpoints = Endpoints {
        authorization: Url::parse(&format!("{origin}/auth")).unwrap(),
        revoke: Url::parse(&format!("{origin}/revoke")).unwrap(),
        token: Url::parse(&format!("{origin}/oauth/token")).unwrap(),
        calendar_events: Url::parse(&format!("{origin}/calendar/events")).unwrap(),
        drive_files: Url::parse(&format!("{origin}/drive/v3/files")).unwrap(),
        drive_upload: Url::parse(&format!("{origin}/upload/drive/v3/files")).unwrap(),
        userinfo: Url::parse(&format!("{origin}/userinfo")).unwrap(),
        google_origin: origin.clone(),
    };
    let credentials = ClientCredentials::new("test-client-id", "test-client-secret").unwrap();
    let client = GoogleClient::with_endpoints(credentials, endpoints).unwrap();
    (listener, client, origin)
}

fn test_http() -> HttpClient {
    HttpClient::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .timeout(HTTP_TIMEOUT)
        .build()
        .unwrap()
}

fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut buffer = [0; 16 * 1024];
    loop {
        let count = stream.read(&mut buffer).unwrap();
        assert_ne!(count, 0, "client closed before sending request");
        bytes.extend_from_slice(&buffer[..count]);
        assert!(bytes.len() <= 16 * 1024 * 1024);
        let Some(header_end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let headers = String::from_utf8_lossy(&bytes[..header_end]);
        let content_length = headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if bytes.len() >= header_end + 4 + content_length {
            return bytes;
        }
    }
}

fn request_target(request: &[u8]) -> String {
    String::from_utf8_lossy(request)
        .lines()
        .next()
        .unwrap()
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .to_owned()
}

fn request_query(request: &[u8], name: &str) -> Option<String> {
    let target = request_target(request);
    let query = target.split_once('?')?.1;
    url::form_urlencoded::parse(query.as_bytes())
        .find_map(|(key, value)| (key == name).then(|| value.into_owned()))
}

fn request_header(request: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(request);
    text.lines().skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    })
}

fn request_body(request: &[u8]) -> &[u8] {
    let header_end = request.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    &request[header_end + 4..]
}

fn respond(stream: &mut TcpStream, status: u16, headers: &[(&str, &str)], body: &[u8]) {
    let reason = match status {
        200 => "OK",
        206 => "Partial Content",
        302 => "Found",
        308 => "Resume Incomplete",
        400 => "Bad Request",
        _ => "Test Response",
    };
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    )
    .unwrap();
    for (name, value) in headers {
        write!(stream, "{name}: {value}\r\n").unwrap();
    }
    write!(stream, "\r\n").unwrap();
    stream.write_all(body).unwrap();
}

fn event_response(items: Value, next: Option<&str>) -> Vec<u8> {
    let mut value = json!({"items":items});
    if let Some(next) = next {
        value["nextPageToken"] = json!(next);
    }
    serde_json::to_vec(&value).unwrap()
}

fn drive_file(backup_id: &str, data: &[u8]) -> Value {
    json!({
        "id":"file_123",
        "name":"backup.zip",
        "mimeType":BACKUP_MIME_TYPE,
        "size":data.len().to_string(),
        "createdTime":"2026-12-03T10:00:00Z",
        "modifiedTime":"2026-12-03T10:00:00Z",
        "md5Checksum":"0123456789abcdef0123456789abcdef",
        "appProperties":{BACKUP_ID_PROPERTY:backup_id}
    })
}

#[test]
fn installed_json_uses_only_native_client_credentials_and_redacts_debug() {
    let client = GoogleClient::from_installed_json(
        r#"{"installed":{"client_id":"id.apps.googleusercontent.com","client_secret":"never-log","auth_uri":"https://attacker.invalid/auth","token_uri":"https://attacker.invalid/token"}}"#,
    )
    .unwrap();
    let debug = format!("{client:?}");
    assert!(!debug.contains("never-log"));
    assert!(!debug.contains("id.apps.googleusercontent.com"));
    assert!(
        GoogleClient::from_installed_json(r#"{"web":{"client_id":"id","client_secret":"secret"}}"#)
            .is_err()
    );
}

#[test]
fn authorization_uses_one_scope_pkce_s256_and_a_bound_loopback_redirect() {
    let (_listener, client, _) = test_server();
    let pending = client
        .begin_authorization(Scope::Drive, Duration::from_secs(30))
        .unwrap();
    let authorization = Url::parse(pending.authorization_url()).unwrap();
    let query: HashMap<_, _> = authorization.query_pairs().into_owned().collect();
    assert_eq!(authorization.host_str(), Some("127.0.0.1"));
    assert_eq!(query.get("scope").map(String::as_str), Some(DRIVE_SCOPE));
    assert_eq!(
        query.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(
        query.get("include_granted_scopes").map(String::as_str),
        Some("false")
    );
    assert_eq!(
        query.get("prompt").map(String::as_str),
        Some("select_account consent")
    );
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(pending.verifier.as_bytes()));
    assert_eq!(query.get("code_challenge"), Some(&challenge));
    assert_eq!(
        pending.redirect_uri().parse::<Url>().unwrap().host_str(),
        Some("127.0.0.1")
    );
    assert_eq!(
        pending.redirect_uri().parse::<Url>().unwrap().path(),
        CALLBACK_PATH
    );
}

#[test]
fn onboarding_requests_profile_name_separately_and_reads_only_the_display_name() {
    let (listener, client, _) = test_server();
    let pending = client
        .begin_authorization_for_onboarding(Scope::Calendar, Duration::from_secs(30), true)
        .unwrap();
    let authorization = Url::parse(pending.authorization_url()).unwrap();
    let scope = authorization
        .query_pairs()
        .find(|(name, _)| name == "scope")
        .unwrap()
        .1;
    assert_eq!(scope, format!("{CALENDAR_SCOPE} {PROFILE_SCOPE}"));

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        assert_eq!(request_target(&request), "/userinfo");
        assert_eq!(
            request_header(&request, "Authorization").as_deref(),
            Some("Bearer short-lived-token")
        );
        respond(
            &mut stream,
            200,
            &[("Content-Type", "application/json")],
            br#"{"name":"Alex Example","email":"must-not-be-read@example.test"}"#,
        );
    });
    let cancel = AtomicBool::new(false);
    assert_eq!(
        client
            .user_profile_name("short-lived-token", &cancel)
            .unwrap(),
        "Alex Example"
    );
    server.join().unwrap();
}

#[test]
fn drive_backup_identity_marks_automatic_notebooks_without_marking_manual_copies() {
    let response = json!({
        "id": "drive-file",
        "name": "Notebook.sonafolio.zip",
        "mimeType": BACKUP_MIME_TYPE,
        "size": "100",
        "createdTime": "2026-01-01T00:00:00Z",
        "modifiedTime": "2026-01-01T00:00:00Z",
        "appProperties": { BACKUP_ID_PROPERTY: "abcdef", AUTOMATIC_NOTEBOOK_PROPERTY: "session_123" }
    });
    let backup = parse_drive_backup(&response).unwrap().unwrap();
    assert_eq!(backup.automatic_notebook_id.as_deref(), Some("session_123"));

    let manual = json!({
        "id": "manual-file",
        "name": "Notebook.sonafolio.zip",
        "mimeType": BACKUP_MIME_TYPE,
        "size": "100",
        "createdTime": "2026-01-01T00:00:00Z",
        "modifiedTime": "2026-01-01T00:00:00Z",
        "appProperties": { BACKUP_ID_PROPERTY: "abcdef" }
    });
    let backup = parse_drive_backup(&manual).unwrap().unwrap();
    assert_eq!(backup.automatic_notebook_id, None);
}

#[test]
fn onboarding_callback_accepts_calendar_without_profile_and_redacts_tokens() {
    let (token_server, client, _) = test_server();
    let pending = client
        .begin_authorization_for_onboarding(Scope::Calendar, Duration::from_secs(30), true)
        .unwrap();
    let auth_url = Url::parse(pending.authorization_url()).unwrap();
    let query: HashMap<_, _> = auth_url.query_pairs().into_owned().collect();
    let state = query.get("state").unwrap().clone();
    let challenge = query.get("code_challenge").unwrap().clone();
    let redirect = Url::parse(pending.redirect_uri()).unwrap();
    let port = redirect.port().unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let worker = thread::spawn(move || pending.wait(&worker_cancel));
    let token_thread = thread::spawn(move || {
        let (mut stream, _) = token_server.accept().unwrap();
        let request = read_request(&mut stream);
        assert_eq!(request_target(&request), "/oauth/token");
        let form: HashMap<_, _> = url::form_urlencoded::parse(request_body(&request))
            .into_owned()
            .collect();
        assert_eq!(
            form.get("client_secret").map(String::as_str),
            Some("test-client-secret")
        );
        assert_eq!(form.get("code").map(String::as_str), Some("test-code"));
        assert_eq!(
            form.get("grant_type").map(String::as_str),
            Some("authorization_code")
        );
        let verifier = form.get("code_verifier").unwrap();
        assert_eq!(
            URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
            challenge
        );
        respond(
            &mut stream,
            200,
            &[("Content-Type", "application/json")],
            &serde_json::to_vec(&json!({
                "access_token":"access-secret",
                "refresh_token":"refresh-secret",
                "expires_in":3600,
                "scope":format!("{CALENDAR_SCOPE} openid")
            }))
            .unwrap(),
        );
    });
    let mut callback = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port))).unwrap();
    write!(
        callback,
        "GET {CALLBACK_PATH}?state={state}&code=test-code HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = Vec::new();
    callback.read_to_end(&mut response).unwrap();
    assert!(String::from_utf8_lossy(&response).contains("Authorization received"));
    let tokens = worker.join().unwrap().unwrap();
    token_thread.join().unwrap();
    assert_eq!(tokens.access_token, "access-secret");
    assert_eq!(tokens.refresh_token.as_deref(), Some("refresh-secret"));
    assert_eq!(tokens.scopes, vec![Scope::Calendar]);
    let debug = format!("{tokens:?}");
    assert!(!debug.contains("access-secret"));
    assert!(!debug.contains("refresh-secret"));
}

#[test]
fn authorization_ignores_a_quiet_preconnect_and_accepts_the_real_callback() {
    let (token_server, client, _) = test_server();
    let pending = client
        .begin_authorization(Scope::Calendar, Duration::from_secs(8))
        .unwrap();
    let auth_url = Url::parse(pending.authorization_url()).unwrap();
    let query: HashMap<_, _> = auth_url.query_pairs().into_owned().collect();
    let state = query.get("state").unwrap().clone();
    let redirect = Url::parse(pending.redirect_uri()).unwrap();
    let port = redirect.port().unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let worker = thread::spawn(move || pending.wait(&worker_cancel));
    let token_thread = thread::spawn(move || {
        let (mut stream, _) = token_server.accept().unwrap();
        let request = read_request(&mut stream);
        let form: HashMap<_, _> = url::form_urlencoded::parse(request_body(&request))
            .into_owned()
            .collect();
        assert_eq!(form.get("code").map(String::as_str), Some("valid-code"));
        respond(
            &mut stream,
            200,
            &[("Content-Type", "application/json")],
            &serde_json::to_vec(&json!({
                "access_token":"access-secret",
                "refresh_token":"refresh-secret",
                "expires_in":3600,
                "scope":CALENDAR_SCOPE
            }))
            .unwrap(),
        );
    });

    let mut quiet = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port))).unwrap();
    quiet
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    thread::sleep(Duration::from_millis(150));
    let mut callback = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port))).unwrap();
    write!(
        callback,
        "GET {CALLBACK_PATH}?state={state}&code=valid-code HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut callback_response = Vec::new();
    callback.read_to_end(&mut callback_response).unwrap();
    assert!(String::from_utf8_lossy(&callback_response).contains("Authorization received"));
    let mut quiet_response = Vec::new();
    quiet.read_to_end(&mut quiet_response).unwrap();
    assert!(String::from_utf8_lossy(&quiet_response).contains("400 Bad Request"));

    let tokens = worker.join().unwrap().unwrap();
    token_thread.join().unwrap();
    assert_eq!(tokens.scopes, vec![Scope::Calendar]);
}

#[test]
fn calendar_pages_expand_instances_and_filter_cancelled_or_declined_events() {
    let (listener, client, _) = test_server();
    let server = thread::spawn(move || {
        let (mut first, _) = listener.accept().unwrap();
        let request = read_request(&mut first);
        let target = request_target(&request);
        assert!(target.contains("singleEvents=true"));
        assert!(target.contains("orderBy=startTime"));
        assert!(target.contains("showDeleted=false"));
        let page1 = json!([
            {
                "id":"cancelled-instance",
                "status":"cancelled",
                "start":{"dateTime":"2026-12-04T10:00:00+01:00"},
                "end":{"dateTime":"2026-12-04T11:00:00+01:00"}
            },
            {
                "id":"declined-instance",
                "summary":"declined",
                "attendees":[{"self":true,"responseStatus":"declined"}],
                "start":{"dateTime":"2026-12-04T12:00:00+01:00"},
                "end":{"dateTime":"2026-12-04T13:00:00+01:00"}
            },
            {
                "id":"series_20261205T090000Z",
                "summary":"Team review",
                "status":"confirmed",
                "transparency":"opaque",
                "start":{"dateTime":"2026-12-05T10:00:00+01:00","timeZone":"Europe/Paris"},
                "end":{"dateTime":"2026-12-05T11:00:00+01:00","timeZone":"Europe/Paris"},
                "recurringEventId":"series",
                "originalStartTime":{"dateTime":"2026-12-05T09:00:00Z"},
                "description":"agenda",
                "attendees":[{"displayName":"Alex","email":"alex@example.test","responseStatus":"accepted","self":true}]
            }
        ]);
        respond(
            &mut first,
            200,
            &[("Content-Type", "application/json")],
            &event_response(page1, Some("next-page")),
        );
        let (mut second, _) = listener.accept().unwrap();
        assert!(request_target(&read_request(&mut second)).contains("pageToken=next-page"));
        let page2 = json!([{
            "id":"all-day",
            "summary":"Public holiday",
            "start":{"date":"2026-12-06"},
            "end":{"date":"2026-12-07"}
        }]);
        respond(
            &mut second,
            200,
            &[("Content-Type", "application/json")],
            &event_response(page2, None),
        );
    });
    let cancel = AtomicBool::new(false);
    let start = OffsetDateTime::from_unix_timestamp(1_796_371_200).unwrap();
    let end = start + time::Duration::days(14);
    let events = client
        .list_calendar_events("access-token", start, end, &cancel)
        .unwrap()
        .events;
    server.join().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].id, "series_20261205T090000Z");
    assert_eq!(events[0].time_zone.as_deref(), Some("Europe/Paris"));
    assert_eq!(events[0].recurring_event_id.as_deref(), Some("series"));
    assert_eq!(
        events[0].original_start_time.as_deref(),
        Some("2026-12-05T09:00:00Z")
    );
    assert_eq!(events[0].attendees[0].name.as_deref(), Some("Alex"));
    assert!(!events[0].all_day);
    assert_eq!(events[1].start, "2026-12-06");
    assert_eq!(events[1].end, "2026-12-07");
    assert!(events[1].all_day);
}

#[test]
fn calendar_failure_does_not_return_a_partial_window() {
    let (listener, client, _) = test_server();
    let server = thread::spawn(move || {
        let (mut first, _) = listener.accept().unwrap();
        assert!(request_target(&read_request(&mut first)).contains("/calendar/events?"));
        respond(
            &mut first,
            200,
            &[("Content-Type", "application/json")],
            &event_response(json!([]), Some("next")),
        );
        let (mut second, _) = listener.accept().unwrap();
        assert!(request_target(&read_request(&mut second)).contains("pageToken=next"));
        respond(
            &mut second,
            503,
            &[("Content-Type", "text/plain")],
            b"private fixture body",
        );
    });
    let cancel = AtomicBool::new(false);
    let start = OffsetDateTime::from_unix_timestamp(1_796_371_200).unwrap();
    let result = client.list_calendar_events(
        "access-token",
        start,
        start + time::Duration::days(14),
        &cancel,
    );
    assert!(matches!(
        result,
        Err(Error::HttpStatus {
            service: "Calendar",
            status: 503
        })
    ));
    server.join().unwrap();
}

#[test]
fn drive_upload_is_resumable_and_marks_the_immutable_automatic_backup_identity() {
    let (listener, client, origin) = test_server();
    let server = thread::spawn(move || {
        let (mut list, _) = listener.accept().unwrap();
        assert!(request_target(&read_request(&mut list)).contains("spaces=appDataFolder"));
        respond(
            &mut list,
            200,
            &[("Content-Type", "application/json")],
            br#"{"files":[]}"#,
        );
        let (mut begin, _) = listener.accept().unwrap();
        let begin_request = read_request(&mut begin);
        assert!(request_target(&begin_request).contains("uploadType=resumable"));
        let metadata: Value = serde_json::from_slice(request_body(&begin_request)).unwrap();
        assert_eq!(metadata["parents"][0], "appDataFolder");
        assert_eq!(metadata["appProperties"][BACKUP_ID_PROPERTY], "backup-123");
        assert_eq!(
            metadata["appProperties"][AUTOMATIC_NOTEBOOK_PROPERTY],
            "local-owner"
        );
        let session = format!("{origin}/upload/drive/v3/files?upload_id=test-session");
        respond(&mut begin, 200, &[("Location", &session)], b"");
        let (mut upload, _) = listener.accept().unwrap();
        let upload_request = read_request(&mut upload);
        assert_eq!(
            request_header(&upload_request, "Content-Range").as_deref(),
            Some("bytes 0-11/12")
        );
        assert_eq!(request_body(&upload_request), b"PK synthetic");
        respond(&mut upload, 503, &[], b"");
        let (mut status, _) = listener.accept().unwrap();
        let request = read_request(&mut status);
        assert_eq!(
            request_header(&request, "Content-Range").as_deref(),
            Some("bytes */12")
        );
        respond(&mut status, 503, &[], b"");
        let (mut status, _) = listener.accept().unwrap();
        let request = read_request(&mut status);
        assert_eq!(
            request_header(&request, "Content-Range").as_deref(),
            Some("bytes */12")
        );
        respond(&mut status, 308, &[("Range", "bytes=0-5")], b"");
        let (mut upload, _) = listener.accept().unwrap();
        let request = read_request(&mut upload);
        assert_eq!(
            request_header(&request, "Content-Range").as_deref(),
            Some("bytes 6-11/12")
        );
        assert_eq!(request_body(&request), b"thetic");
        let response = serde_json::to_vec(&drive_file("backup-123", b"PK synthetic")).unwrap();
        respond(
            &mut upload,
            200,
            &[("Content-Type", "application/json")],
            &response,
        );
    });
    let bytes = b"PK synthetic".to_vec();
    let mut reader = io::Cursor::new(bytes.clone());
    let cancel = AtomicBool::new(false);
    let backup = client
        .upload_backup_archive(
            "access-token",
            BackupArchive {
                id: "backup-123",
                name: "backup.zip",
                size: bytes.len() as u64,
                automatic_owner: Some("local-owner"),
            },
            &mut reader,
            &cancel,
        )
        .unwrap();
    server.join().unwrap();
    assert_eq!(backup.id, "file_123");
    assert_eq!(backup.backup_id, "backup-123");
    assert_eq!(backup.size, bytes.len() as u64);
    assert_eq!(
        backup.md5_checksum.as_deref(),
        Some("0123456789abcdef0123456789abcdef")
    );
}

#[test]
fn automatic_backup_reuses_identical_manual_archive_and_keeps_it_protected() {
    let (listener, client, _) = test_server();
    let data = b"PK synthetic";
    let server = thread::spawn(move || {
        let (mut list, _) = listener.accept().unwrap();
        assert!(request_target(&read_request(&mut list)).contains("spaces=appDataFolder"));
        let body = json!({"files":[drive_file("same-bytes", data)]});
        respond(
            &mut list,
            200,
            &[("Content-Type", "application/json")],
            &serde_json::to_vec(&body).unwrap(),
        );
    });
    let cancel = AtomicBool::new(false);
    let backup = client
        .upload_backup_archive(
            "access-token",
            BackupArchive {
                id: "same-bytes",
                name: "backup.zip",
                size: data.len() as u64,
                automatic_owner: Some("this-notebook"),
            },
            &mut io::Cursor::new(data),
            &cancel,
        )
        .unwrap();
    server.join().unwrap();
    assert_eq!(backup.automatic_notebook_id, None);
    assert!(matches!(
        client.delete_automatic_drive_backup("access-token", &backup, "this-notebook", &cancel),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn drive_download_uses_bounded_validated_ranges_and_only_accepts_app_backups() {
    let (listener, client, _) = test_server();
    let data = b"PK synthetic backup".to_vec();
    let server_data = data.clone();
    let server = thread::spawn(move || {
        let (mut metadata, _) = listener.accept().unwrap();
        let request = read_request(&mut metadata);
        assert_eq!(
            request_query(&request, "fields").as_deref(),
            Some(DRIVE_FILE_FIELDS),
            "the metadata query must request every field parse_drive_backup requires"
        );
        let response = serde_json::to_vec(&drive_file("backup-123", &server_data)).unwrap();
        respond(
            &mut metadata,
            200,
            &[("Content-Type", "application/json")],
            &response,
        );
        let (mut media, _) = listener.accept().unwrap();
        assert_eq!(
            request_header(&read_request(&mut media), "Range").as_deref(),
            Some("bytes=0-18")
        );
        respond(
            &mut media,
            206,
            &[("Content-Range", "bytes 0-18/19")],
            &server_data,
        );
    });
    let cancel = AtomicBool::new(false);
    let mut output = Vec::new();
    let downloaded = client
        .download_drive_backup("access-token", "file_123", &mut output, &cancel)
        .unwrap();
    server.join().unwrap();
    assert_eq!(downloaded, data.len() as u64);
    assert_eq!(output, data);
}

#[test]
fn calendar_feed_urls_are_restricted_to_secret_google_ical_paths() {
    assert!(validate_calendar_feed_url(
        "https://calendar.google.com/calendar/ical/team%40example.com/private-secret123/basic.ics"
    )
    .is_ok());
    assert!(
        validate_calendar_feed_url(
            "https://calendar.google.com/calendar/ical/team%40example.com/public/basic.ics"
        )
        .is_ok()
    );
    for invalid in [
        "http://calendar.google.com/calendar/ical/team/private-secret/basic.ics",
        "https://evil.example/calendar/ical/team/private-secret/basic.ics",
        "https://calendar.google.com:8443/calendar/ical/team/private-secret/basic.ics",
        "https://user@calendar.google.com/calendar/ical/team/private-secret/basic.ics",
        "https://calendar.google.com/calendar/ical/team/private-secret/basic.ics?x=1",
        "https://calendar.google.com/calendar/ical/team/public/basic.ics#fragment",
        "https://calendar.google.com/calendar/ical/team/private-/basic.ics",
        "https://calendar.google.com/calendar/ical/team/secret/basic.ics",
        "https://calendar.google.com/calendar/ical/team/private-secret/extra/basic.ics",
    ] {
        assert!(
            validate_calendar_feed_url(invalid).is_err(),
            "accepted {invalid}"
        );
    }
}

#[test]
fn feed_fetch_rejects_redirects_without_disclosing_the_secret_url() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = Url::parse(&format!(
        "http://{}/fixture",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request(&mut stream);
        respond(
            &mut stream,
            302,
            &[("Location", "https://attacker.invalid/secret")],
            b"",
        );
    });
    let cancel = AtomicBool::new(false);
    let error = fetch_calendar_feed_with_client(&test_http(), &url, &cancel).unwrap_err();
    assert_eq!(
        error,
        Error::HttpStatus {
            service: "Calendar",
            status: 302
        }
    );
    assert!(!error.to_string().contains("attacker.invalid"));
    server.join().unwrap();
}

#[test]
fn feed_fetch_enforces_content_length_limit_and_cancellation() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = Url::parse(&format!(
        "http://{}/fixture",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request(&mut stream);
        respond(
            &mut stream,
            200,
            &[],
            b"BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
        );
    });
    let cancelled = AtomicBool::new(true);
    assert_eq!(
        fetch_calendar_feed_with_client(&test_http(), &url, &cancelled),
        Err(Error::Cancelled)
    );
    drop(server);

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = Url::parse(&format!(
        "http://{}/fixture",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request(&mut stream);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            MAX_CALENDAR_FEED_BYTES + 1
        )
        .unwrap();
    });
    let cancelled = AtomicBool::new(false);
    assert_eq!(
        fetch_calendar_feed_with_client(&test_http(), &url, &cancelled),
        Err(Error::ResponseTooLarge)
    );
    server.join().unwrap();
}

#[test]
fn refresh_response_without_scope_preserves_the_scope_bound_grant() {
    let (listener, client, _) = test_server();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let form: HashMap<_, _> = url::form_urlencoded::parse(request_body(&request))
            .into_owned()
            .collect();
        assert_eq!(
            form.get("grant_type").map(String::as_str),
            Some("refresh_token")
        );
        assert_eq!(
            form.get("refresh_token").map(String::as_str),
            Some("refresh-token")
        );
        respond(
            &mut stream,
            200,
            &[("Content-Type", "application/json")],
            br#"{"access_token":"new-access-token","expires_in":3600}"#,
        );
    });
    let cancel = AtomicBool::new(false);
    let tokens = client
        .refresh("refresh-token", Scope::Drive, &cancel)
        .unwrap();
    server.join().unwrap();
    assert_eq!(tokens.scopes, vec![Scope::Drive]);
    assert_eq!(tokens.refresh_token.as_deref(), Some("refresh-token"));
}

#[test]
fn refresh_reports_revocation_and_rejects_a_different_scope() {
    let (listener, client, _) = test_server();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request(&mut stream);
        respond(
            &mut stream,
            400,
            &[("Content-Type", "application/json")],
            br#"{"error":"invalid_grant","error_description":"secret provider detail"}"#,
        );
    });
    let cancel = AtomicBool::new(false);
    let error = client
        .refresh("refresh-token", Scope::Drive, &cancel)
        .unwrap_err();
    assert_eq!(error, Error::NeedsReconnect);
    assert!(!error.to_string().contains("secret provider detail"));
    server.join().unwrap();
}

#[test]
fn desktop_calendar_requests_only_owned_events() {
    let (_, client, _) = test_server();
    let pending = client
        .begin_authorization(Scope::Calendar, Duration::from_secs(30))
        .unwrap();
    let url = Url::parse(pending.authorization_url()).unwrap();
    let scope = url.query_pairs().find(|(key, _)| key == "scope").unwrap().1;
    assert_eq!(
        scope,
        "https://www.googleapis.com/auth/calendar.events.owned.readonly"
    );
}

#[test]
fn revoke_keeps_the_token_out_of_the_request_url() {
    let (listener, client, _) = test_server();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        assert_eq!(request_target(&request), "/revoke");
        assert!(request.ends_with(b"token=synthetic-refresh-token"));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
    });
    client.revoke("synthetic-refresh-token").unwrap();
    server.join().unwrap();
}

#[test]
fn calendar_cache_limits_account_for_age_and_revalidation_directives() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CACHE_CONTROL,
        "private, max-age=120".parse().unwrap(),
    );
    headers.insert(reqwest::header::AGE, "20".parse().unwrap());
    assert_eq!(calendar_freshness(&headers), Some(Duration::from_secs(100)));
    headers.append(reqwest::header::CACHE_CONTROL, "no-store".parse().unwrap());
    assert_eq!(calendar_freshness(&headers), Some(Duration::ZERO));
}

#[test]
fn conference_video_and_location_survive_calendar_parsing() {
    let mut event = serde_json::json!({"id":"event","start":{"dateTime":"2026-12-03T10:00:00Z"},"end":{"dateTime":"2026-12-03T11:00:00Z"},"location":"https://zoom.us/j/123456789"});
    assert_eq!(
        parse_calendar_event(&event)
            .unwrap()
            .unwrap()
            .join_url
            .as_deref(),
        Some("https://zoom.us/j/123456789")
    );
    event["conferenceData"] = serde_json::json!({"entryPoints":[{"entryPointType":"phone","uri":"tel:1234"},{"entryPointType":"video","uri":"https://teams.microsoft.com/meet/123"}]});
    assert_eq!(
        parse_calendar_event(&event)
            .unwrap()
            .unwrap()
            .join_url
            .as_deref(),
        Some("https://teams.microsoft.com/meet/123")
    );
}

#[test]
fn documents_use_only_selected_file_grants_and_never_serialize_content() {
    let (listener, client, _) = test_server();
    let pending = client
        .begin_authorization(Scope::Documents, Duration::from_secs(30))
        .unwrap();
    let url = Url::parse(pending.authorization_url()).unwrap();
    let query = url.query_pairs().collect::<HashMap<_, _>>();
    assert_eq!(query["scope"], DOCUMENT_SCOPE);
    assert_eq!(query["access_type"], "online");
    let mut tokens = OAuthTokens {
        access_token: "test".into(),
        refresh_token: None,
        expires_in_seconds: 300,
        expires_at_unix: 0,
        scopes: vec![Scope::Calendar],
    };
    assert!(matches!(
        client.read_document(&tokens, "deck"),
        Err(Error::ScopeMissing)
    ));
    tokens.scopes = vec![Scope::Documents];
    assert!(client.read_document(&tokens, "../secrets").is_err());
    let server = thread::spawn(move || {
        for (path, body) in [
            (
                "/drive/v3/files/deck",
                r#"{"id":"deck","name":"Slides","mimeType":"application/vnd.google-apps.presentation","trashed":false,"capabilities":{"canDownload":true}}"#,
            ),
            ("/drive/v3/files/deck/export", "private slide"),
            ("/upload/drive/v3/files", r#"{"id":"summary"}"#),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            let request = read_request(&mut socket);
            assert_eq!(request_target(&request).split('?').next().unwrap(), path);
            assert_eq!(
                request_header(&request, "Authorization").unwrap(),
                "Bearer test"
            );
            if path.starts_with("/upload") {
                assert_eq!(request_query(&request, "uploadType").unwrap(), "multipart");
                let text = std::str::from_utf8(request_body(&request)).unwrap();
                assert!(text.contains("application/vnd.google-apps.document"));
                assert!(text.contains("Réunion"));
                assert!(!text.contains("private slide"));
            }
            respond(
                &mut socket,
                200,
                &[("Content-Type", "application/json")],
                body.as_bytes(),
            );
        }
    });
    let doc = client.read_document(&tokens, "deck").unwrap();
    assert_eq!(doc.text, "private slide");
    let settings = serde_json::to_string(&doc).unwrap();
    assert!(!settings.contains("private slide"));
    assert_eq!(
        client
            .create_document(&tokens, "Minutes", "Réunion")
            .unwrap(),
        "https://docs.google.com/document/d/summary/edit"
    );
    server.join().unwrap();
}
#[test]
fn pasted_links_are_canonical_google_files() {
    for bad in [
        "https://docs.google.com.example.org/document/d/test",
        "http://docs.google.com/document/d/test",
        "https://docs.google.com/document/d/a%2Fb",
        "https://drive.google.com/drive/folders/test",
    ] {
        assert!(DriveDocument::from_link(bad).is_none());
    }
    let deck =
        DriveDocument::from_link("https://docs.google.com/presentation/d/demo_1/edit?usp=sharing")
            .unwrap();
    assert_eq!(
        deck.url().unwrap(),
        "https://drive.google.com/open?id=demo_1"
    );
}
