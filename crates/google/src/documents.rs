//! Per-file OAuth. The browser only receives a short-lived access token, never client secrets.
use super::*;

const DOC: &str = "application/vnd.google-apps.document";
const SLIDES: &str = "application/vnd.google-apps.presentation";
const MAX_TEXT: usize = 2 * 1024 * 1024;
#[derive(Clone, Serialize, Deserialize)]
pub struct DriveDocument {
    pub id: String,
    pub name: String,
    // Source text never enters preferences or backups.
    #[serde(skip)]
    pub text: String,
}
impl DriveDocument {
    pub fn from_link(link: &str) -> Option<Self> {
        let url = Url::parse(link.trim()).ok()?;
        if url.scheme() != "https" || url.port().is_some() || !url.username().is_empty() {
            return None;
        }
        let parts = url.path_segments()?.collect::<Vec<_>>();
        let (id, kind) = match (url.host_str()?, parts.as_slice()) {
            ("docs.google.com", ["document", "d", id, ..]) => (*id, "Google Docs"),
            ("docs.google.com", ["presentation", "d", id, ..]) => (*id, "Google Slides"),
            ("drive.google.com", ["file", "d", id, ..]) => (*id, "Google Drive"),
            _ => return None,
        };
        validate_drive_id(id).ok()?;
        Some(Self {
            id: id.into(),
            name: format!("{kind} · {}", id.chars().take(8).collect::<String>()),
            text: String::new(),
        })
    }

    pub fn url(&self) -> Option<String> {
        validate_drive_id(&self.id).ok()?;
        Some(format!("https://drive.google.com/open?id={}", self.id))
    }
}
fn access(tokens: &OAuthTokens) -> Result<&str> {
    if tokens.scopes != [Scope::Documents] {
        return Err(Error::ScopeMissing);
    }
    Ok(&tokens.access_token)
}

impl GoogleClient {
    pub fn create_document(&self, tokens: &OAuthTokens, title: &str, text: &str) -> Result<String> {
        if text.trim().is_empty() || text.len() > MAX_TEXT {
            return Err(Error::InvalidInput(
                "Choose a nonempty document up to 2 MB.",
            ));
        }
        let boundary = random_token();
        let meta = json!({"name":title.chars().take(200).collect::<String>(),"mimeType":DOC});
        let body = format!(
            "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{meta}\r\n--{boundary}\r\nContent-Type: text/plain; charset=UTF-8\r\n\r\n{text}\r\n--{boundary}--\r\n"
        );
        let response = self
            .http
            .post(self.endpoints.drive_upload.clone())
            .bearer_auth(access(tokens)?)
            .query(&[("uploadType", "multipart"), ("fields", "id")])
            .header(
                CONTENT_TYPE,
                format!("multipart/related; boundary={boundary}"),
            )
            .body(body)
            .send()
            .map_err(|_| Error::Transport("Drive"))?;
        let data = self.json_response(response, "Drive", 8192)?;
        let id = data["id"].as_str().unwrap_or_default();
        validate_drive_id(id)?;
        Ok(format!("https://docs.google.com/document/d/{id}/edit"))
    }

    pub fn read_document(&self, tokens: &OAuthTokens, id: &str) -> Result<DriveDocument> {
        validate_drive_id(id)?;
        let mut file = self.endpoints.drive_files.clone();
        file.path_segments_mut()
            .map_err(|_| Error::ClientSetup)?
            .push(id);
        let token = access(tokens)?;
        let response = self
            .http
            .get(file.clone())
            .bearer_auth(token)
            .query(&[
                ("supportsAllDrives", "true"),
                (
                    "fields",
                    "id,name,mimeType,trashed,capabilities(canDownload)",
                ),
            ])
            .send()
            .map_err(|_| Error::Transport("Drive"))?;
        let meta = self.json_response(response, "Drive", 64 * 1024)?;
        if meta["id"] != id
            || meta["trashed"] != false
            || meta["capabilities"]["canDownload"] != true
        {
            return Err(Error::InvalidInput(
                "This file is unavailable for download.",
            ));
        }
        match meta["mimeType"].as_str() {
            Some(DOC | SLIDES) => {
                file.path_segments_mut()
                    .map_err(|_| Error::ClientSetup)?
                    .push("export");
                file.query_pairs_mut().append_pair("mimeType", "text/plain");
            }
            Some("text/plain") => {
                file.query_pairs_mut()
                    .extend_pairs([("alt", "media"), ("supportsAllDrives", "true")]);
            }
            _ => {
                return Err(Error::InvalidInput(
                    "Choose Google Docs, Google Slides or plain text.",
                ));
            }
        }
        let response = self
            .http
            .get(file)
            .bearer_auth(token)
            .send()
            .map_err(|_| Error::Transport("Drive"))?;
        if !response.status().is_success() {
            return Err(Error::HttpStatus {
                service: "Drive",
                status: response.status().as_u16(),
            });
        }
        let text = String::from_utf8(read_bounded(response, MAX_TEXT)?)
            .map_err(|_| Error::Protocol("Invalid document text."))?;
        Ok(DriveDocument {
            id: id.into(),
            name: meta["name"]
                .as_str()
                .unwrap_or("Drive")
                .chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect(),
            text,
        })
    }

    fn picker_key() -> String {
        std::env::var("SONAFOLIO_GOOGLE_PICKER_KEY")
            .ok()
            .or_else(|| option_env!("SONAFOLIO_GOOGLE_PICKER_KEY").map(str::to_owned))
            .unwrap_or_default()
    }

    pub fn picker_available() -> bool {
        !Self::picker_key().is_empty()
    }

    pub fn picker(&self, tokens: &OAuthTokens) -> Result<Picker> {
        let key = Self::picker_key();
        if key.is_empty() {
            return Err(Error::InvalidInput(
                "This build needs a Google Picker API key to attach files.",
            ));
        }
        let app = self
            .credentials
            .client_id
            .split('-')
            .next()
            .unwrap_or_default();
        if app.is_empty() || !app.bytes().all(|c| c.is_ascii_digit()) {
            return Err(Error::InvalidCredentials);
        }
        Picker::new(json!({"key":key,"app":app,"access":access(tokens)?}))
    }
}

pub struct Picker {
    listener: TcpListener,
    state: String,
    page: String,
    pub url: String,
}
impl Picker {
    fn new(config: Value) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|_| Error::Io)?;
        listener.set_nonblocking(true).map_err(|_| Error::Io)?;
        let state = random_token();
        let addr = listener.local_addr().map_err(|_| Error::Io)?;
        let url = format!("http://{addr}{CALLBACK_PATH}?state={state}&code=show");
        let page = include_str!("picker.html")
            .replace("/*CONFIG*/", &config.to_string().replace('<', "\\u003c"));
        Ok(Self {
            listener,
            state,
            page,
            url,
        })
    }
    pub fn wait(self, cancel: &AtomicBool) -> Result<String> {
        let start = Instant::now();
        let timeout = Duration::from_secs(180);
        let mut shown = false;
        while start.elapsed() < timeout {
            check_cancelled(cancel)?;
            let mut socket = match self.listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(POLL_INTERVAL);
                    continue;
                }
                Err(_) => return Err(Error::Io),
            };
            socket.set_nonblocking(true).map_err(|_| Error::Io)?;
            let Ok(code) = read_callback(
                &mut socket,
                &self.url,
                &self.state,
                cancel,
                start,
                timeout,
                Instant::now() + CALLBACK_SOCKET_TIMEOUT,
            ) else {
                continue;
            };
            if !shown && code == "show" {
                socket.set_nonblocking(false).map_err(|_| Error::Io)?;
                socket
                    .set_write_timeout(Some(CALLBACK_SOCKET_TIMEOUT))
                    .map_err(|_| Error::Io)?;
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",self.page.len(),self.page).map_err(|_|Error::Io)?;
                shown = true;
            } else if shown {
                let _ = write_callback_response(&mut socket, 200, "Return to Sonafolio.");
                let id = code.strip_prefix("file-").ok_or(Error::Cancelled)?;
                validate_drive_id(id)?;
                return Ok(id.into());
            }
        }
        Err(Error::Timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picker_is_one_time_and_keeps_token_out_of_url() {
        let picker = Picker::new(json!({"access":"sensitive</script>"})).unwrap();
        let url = picker.url.clone();
        assert!(!url.contains("sensitive"));
        let worker = thread::spawn(move || picker.wait(&AtomicBool::new(false)));
        let browser = HttpClient::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let page = browser.get(&url).send().unwrap();
        assert_eq!(page.headers()["cache-control"], "no-store");
        let body = page.text().unwrap();
        assert!(body.contains("sensitive") && !body.contains("sensitive</script>"));
        let response = browser
            .get(url.replace("code=show", "code=file-deck"))
            .send()
            .unwrap();
        assert!(response.status().is_success());
        assert_eq!(worker.join().unwrap().unwrap(), "deck");
    }
}
