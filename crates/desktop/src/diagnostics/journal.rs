use super::{Failure, Operation};
use chrono::{DateTime, Utc};
use localscribe_assistant::SummaryPhase;
use localscribe_recorder::{Phase, Progress, RemoteTarget};
use serde::Serialize;
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Sender, SyncSender},
    thread,
    time::Duration,
};

#[derive(Clone)]
pub(crate) struct Journal(SyncSender<Command>);

enum Command {
    Write(Entry),
    Drain(Sender<()>),
}

#[derive(Serialize)]
struct Entry {
    #[serde(rename = "timestampUtc")]
    at: DateTime<Utc>,
    #[serde(flatten)]
    event: Event,
}

// Archive only typed app state. There is no field for paths, titles, endpoint
// addresses, model output, or error text supplied by an operating system.
#[derive(Serialize)]
#[serde(
    tag = "event",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum Event {
    AppStarted {
        version: String,
        platform: &'static str,
        architecture: &'static str,
    },
    RecordingState {
        #[serde(flatten)]
        state: RecordingState,
    },
    RecordingSaved {
        transcription_incomplete: bool,
    },
    RecordingRecovery {
        recovered: usize,
        issues: usize,
    },
    Summary {
        phase: SummaryActivity,
    },
    Error {
        operation: Operation,
        problem: Failure,
        os_code: Option<i32>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum MeetingSource {
    MicrophoneOnly,
    App,
    System,
    BrowserTab,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RecordingState {
    phase: &'static str,
    source: MeetingSource,
    system_audio_fallback: bool,
    low_disk_space: bool,
    microphone_fell_back: bool,
    microphone_stalled: bool,
    meeting_audio_stalled: bool,
    microphone_silent: bool,
    meeting_audio_silent: bool,
    microphone_near_zero: bool,
    meeting_audio_near_zero: bool,
}

impl From<&Progress> for RecordingState {
    fn from(progress: &Progress) -> Self {
        let phase = match progress.phase {
            Phase::Recording => "recording",
            Phase::Paused => "paused",
            Phase::Finalizing => "finalizing",
            Phase::Transcribing => "transcribing",
        };
        let source = match progress.remote.target {
            RemoteTarget::None => MeetingSource::MicrophoneOnly,
            RemoteTarget::Process(_) => MeetingSource::App,
            RemoteTarget::System => MeetingSource::System,
            RemoteTarget::Browser => MeetingSource::BrowserTab,
        };
        let health = progress.capture_health;
        Self {
            phase,
            source,
            system_audio_fallback: progress.remote.automatic_system_fallback,
            low_disk_space: progress.low_disk_space,
            microphone_fell_back: progress.microphone_fell_back,
            microphone_stalled: health.microphone_stalled,
            meeting_audio_stalled: health.meeting_stalled,
            microphone_silent: health.microphone_silent,
            meeting_audio_silent: health.meeting_silent,
            microphone_near_zero: health.microphone_near_zero,
            meeting_audio_near_zero: health.meeting_near_zero,
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SummaryActivity {
    Queued,
    ReadingTranscript,
    CombiningNotes,
    Generating,
    SwitchingEngine,
    Retrying,
    Saved,
    AlreadySaved,
    Cancelled,
    Failed,
}

impl From<SummaryPhase> for SummaryActivity {
    fn from(phase: SummaryPhase) -> Self {
        match phase {
            SummaryPhase::ReadingTranscript => Self::ReadingTranscript,
            SummaryPhase::CombiningNotes => Self::CombiningNotes,
            SummaryPhase::Generating => Self::Generating,
            SummaryPhase::SwitchingEngine => Self::SwitchingEngine,
            SummaryPhase::Retrying => Self::Retrying,
        }
    }
}

impl Journal {
    pub(super) fn start(folder: PathBuf) -> io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(128);
        thread::Builder::new()
            .name("localscribe-diagnostics".into())
            .spawn(move || {
                while let Ok(command) = receiver.recv() {
                    match command {
                        Command::Write(entry) => {
                            let _ = append(&folder, &entry);
                        }
                        Command::Drain(acknowledge) => {
                            let _ = acknowledge.send(());
                        }
                    }
                }
            })?;
        Ok(Self(sender))
    }

    pub(super) fn push(&self, event: Event) {
        let _ = self.0.try_send(Command::Write(Entry {
            at: Utc::now(),
            event,
        }));
    }

    pub(crate) fn summary(&self, phase: SummaryActivity) {
        self.push(Event::Summary { phase });
    }

    pub(super) fn drain(&self) {
        let (acknowledge, completed) = mpsc::channel();
        if self.0.try_send(Command::Drain(acknowledge)).is_ok() {
            let _ = completed.recv_timeout(Duration::from_millis(150));
        }
    }
}

fn append(folder: &Path, entry: &Entry) -> io::Result<()> {
    let mut line = serde_json::to_vec(entry).map_err(io::Error::other)?;
    line.push(b'\n');
    fs::create_dir_all(folder)?;
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(folder.join(".diagnostics.lock"))?;
    lock.lock()?;
    options
        .append(true)
        .open(folder.join(format!("diag-{}.jsonl", entry.at.format("%Y%m"))))?
        .write_all(&line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_routes_each_entry_to_its_own_month() {
        let root = tempfile::tempdir().unwrap();
        let at = |text: &str| text.parse::<DateTime<Utc>>().unwrap();
        append(
            root.path(),
            &Entry {
                at: at("2026-10-31T23:59:59Z"),
                event: Event::Summary {
                    phase: SummaryActivity::Retrying,
                },
            },
        )
        .unwrap();
        for phase in [SummaryActivity::Generating, SummaryActivity::Saved] {
            append(
                root.path(),
                &Entry {
                    at: at("2026-11-01T00:00:00Z"),
                    event: Event::Summary { phase },
                },
            )
            .unwrap();
        }
        let october = fs::read_to_string(root.path().join("diag-202610.jsonl")).unwrap();
        let november = fs::read_to_string(root.path().join("diag-202611.jsonl")).unwrap();
        let phases = |lines: &str| {
            lines
                .lines()
                .map(|line| {
                    let value: serde_json::Value = serde_json::from_str(line).unwrap();
                    assert_eq!(value["event"], "summary");
                    value["phase"].as_str().unwrap().to_owned()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(phases(&october), ["retrying"]);
        assert_eq!(phases(&november), ["generating", "saved"]);
    }
}
