//! Control commands use a separate same-user channel from the recording transport.
use serde::{Deserialize, Serialize};
pub const ENDPOINT: &str = "Sonafolio-Meeting-Companion-v1";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub companion: u8,
    pub profile: String,
    pub document: String,
    pub url: String,
    pub ticket: Option<String>,
    #[serde(flatten)]
    pub command: Command,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Command {
    Hello,
    Trust,
    Start {
        mode: String,
    },
    Bind,
    Heartbeat,
    Snapshot {
        cursor: [usize; 2],
        summary: bool,
    },
    MeetingMute {
        muted: Option<bool>,
    },
    Notes {
        before: String,
        after: String,
        revision: u64,
    },
    Ask {
        question: String,
    },
    Microphone {
        muted: bool,
    },
    Pause,
    Resume,
    Stop,
    OpenNotebook,
    OpenSetup {
        destination: Option<String>,
    },
    Detach,
}

#[derive(Deserialize, Serialize)]
pub struct Envelope {
    pub origin: String,
    pub request: Request,
}

impl Request {
    pub fn valid(&self) -> bool {
        self.companion == 1
            && uuid::Uuid::parse_str(&self.profile).is_ok()
            && uuid::Uuid::parse_str(&self.document).is_ok()
            && self.url.len() <= 4096
            && !self.url.chars().any(char::is_control)
            && crate::provider_for(&self.url).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn microphone_requests_require_an_explicit_state() {
        let request = |payload| serde_json::from_str::<Command>(payload);
        assert!(request(r#"{"kind":"microphone"}"#).is_err());
        assert!(matches!(
            request(r#"{"kind":"microphone","muted":true}"#),
            Ok(Command::Microphone { muted: true })
        ));
    }

    #[test]
    fn validates_version_profile_document_and_meeting_route() {
        let mut request = Request {
            companion: 1,
            profile: uuid::Uuid::new_v4().to_string(),
            document: uuid::Uuid::new_v4().to_string(),
            url: "https://app.zoom.us/wc/123456789/join".into(),
            ticket: None,
            command: Command::Hello,
        };
        assert!(request.valid());
        request.url = "https://app.zoom.us.example.com/wc/123456789/join".into();
        assert!(!request.valid());
        request.url = "https://meet.google.com/abc-defg-hij".into();
        assert!(request.valid());
        request.document = String::new();
        assert!(!request.valid());
    }

    #[test]
    fn zoom_invitation_and_web_client_have_the_same_meeting_identity() {
        let invite = crate::meeting_identity("https://zoom.us/j/123456789?pwd=example").unwrap();
        assert_eq!(
            crate::meeting_identity("https://app.zoom.us/wc/123456789/join").as_deref(),
            Some(invite.as_str())
        );
        assert!(crate::meeting_identity("https://teams.microsoft.com/v2/").is_none());
    }
}
