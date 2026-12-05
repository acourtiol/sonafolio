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
    Snapshot {
        cursor: [usize; 2],
        summary: bool,
    },
    Notes {
        before: String,
        after: String,
        revision: u64,
    },
    Ask {
        question: String,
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
