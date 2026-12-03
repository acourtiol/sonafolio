mod journal;

use crate::{Reader, appearance::language, button};
use chrono::{DateTime, Utc};
use gpui::{ClipboardItem, Context, Role, div, prelude::*};
use journal::{Event, RecordingState};
use localscribe_notebook::vocabulary::store::user_settings_dir;
use localscribe_recorder::{Progress, RecoveryReport};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::PathBuf,
};

pub(super) use journal::{Journal, SummaryActivity};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Operation {
    OpenFolder,
    StartRecording,
    ChangeMeetingAudio,
    SaveRecording,
    RecoverRecording,
    Import,
    Retranscribe,
    Summary,
    Export,
    AppUpdate,
    Trash,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Failure {
    AccessDenied,
    MissingFile,
    InvalidInput,
    InsufficientDiskSpace,
    Deadline,
    RemoteService,
    Model,
    Io,
}

impl From<io::ErrorKind> for Failure {
    fn from(kind: io::ErrorKind) -> Self {
        match kind {
            io::ErrorKind::PermissionDenied => Self::AccessDenied,
            io::ErrorKind::NotFound => Self::MissingFile,
            io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => Self::InvalidInput,
            io::ErrorKind::StorageFull => Self::InsufficientDiskSpace,
            io::ErrorKind::TimedOut => Self::Deadline,
            _ => Self::Io,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Incident {
    timestamp: i64,
    operation: Operation,
    problem: Failure,
    os_code: Option<i32>,
}

impl Incident {
    fn report(&self, version: &str) -> String {
        let timestamp = DateTime::from_timestamp(self.timestamp, 0)
            .map(|date| date.to_rfc3339())
            .unwrap_or_default();
        let mut text = format!(
            "LocalScribe {version}\n{} {}\n{timestamp}\nOperation: {:?}\nError: {:?}",
            std::env::consts::OS,
            std::env::consts::ARCH,
            self.operation,
            self.problem,
        );
        if let Some(os_code) = self.os_code {
            text.push_str(&format!("\nOS error code: {os_code}"));
        }
        text
    }
}

pub(super) struct Diagnostics {
    latest: Option<Incident>,
    journal: Option<Journal>,
    recording_state: Option<RecordingState>,
}

impl Diagnostics {
    pub fn load() -> Self {
        let latest = folder()
            .and_then(|path| fs::File::open(path.join("last-error.json")).ok())
            .and_then(|file| serde_json::from_reader(file.take(4096)).ok());
        Self {
            latest,
            journal: None,
            recording_state: None,
        }
    }

    fn start(&mut self) -> Option<Journal> {
        if self.journal.is_some() {
            return None;
        }
        let journal = Journal::start(folder()?).ok()?;
        journal.push(Event::AppStarted {
            version: app_version(),
            platform: std::env::consts::OS,
            architecture: std::env::consts::ARCH,
        });
        self.journal = Some(journal.clone());
        Some(journal)
    }

    pub(super) fn journal(&self) -> Option<Journal> {
        self.journal.clone()
    }

    pub(super) fn recording_changed(&mut self, progress: &Progress) {
        let state = RecordingState::from(progress);
        if self.recording_state != Some(state) {
            self.recording_state = Some(state);
            self.push(Event::RecordingState { state });
        }
    }

    pub(super) fn recording_ended(&mut self, transcription_incomplete: Option<bool>) {
        self.recording_state = None;
        if let Some(transcription_incomplete) = transcription_incomplete {
            self.push(Event::RecordingSaved {
                transcription_incomplete,
            });
        }
    }

    pub(super) fn recovery_finished(&mut self, report: &io::Result<RecoveryReport>) {
        match report {
            Ok(report) if !report.recovered.is_empty() || !report.issues.is_empty() => {
                self.push(Event::RecordingRecovery {
                    recovered: report.recovered.len(),
                    issues: report.issues.len(),
                });
            }
            Err(error) => self.record(
                Operation::RecoverRecording,
                error.kind().into(),
                error.raw_os_error(),
            ),
            Ok(_) => {}
        }
    }

    fn push(&self, event: Event) {
        if let Some(journal) = &self.journal {
            journal.push(event);
        }
    }

    fn record(&mut self, operation: Operation, problem: Failure, os_code: Option<i32>) {
        let incident = Incident {
            timestamp: Utc::now().timestamp(),
            operation,
            problem,
            os_code,
        };
        // The entire record is typed. OS/app messages and user paths are kept
        // out of the support report, including errors received from helpers.
        if let Some(folder) = folder() {
            _ = write_incident(folder, &incident);
        }
        self.latest = Some(incident);
        self.push(Event::Error {
            operation,
            problem,
            os_code,
        });
    }
}

fn app_version() -> String {
    localscribe_app_updates::installed_version().unwrap_or_else(|| env!("CARGO_PKG_VERSION").into())
}

fn folder() -> Option<PathBuf> {
    user_settings_dir().map(|directory| directory.join("diagnostics"))
}

fn write_incident(folder: PathBuf, incident: &Incident) -> io::Result<()> {
    fs::create_dir_all(&folder)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&folder)?;
    serde_json::to_writer_pretty(&mut temporary, incident).map_err(io::Error::other)?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(folder.join("last-error.json"))
        .map_err(|error| error.error)?;
    Ok(())
}

impl Reader {
    pub(super) fn start_diagnostics(&mut self, cx: &mut Context<Self>) {
        if let Some(journal) = self.diagnostics.start() {
            cx.on_app_quit(move |_, cx| {
                let journal = journal.clone();
                cx.background_spawn(async move { journal.drain() })
            })
            .detach();
        }
    }

    pub(super) fn note_io_error(&mut self, operation: Operation, error: &io::Error) {
        if error.kind() != io::ErrorKind::Interrupted {
            self.diagnostics
                .record(operation, error.kind().into(), error.raw_os_error());
        }
    }

    pub(super) fn note_summary_error(&mut self, error: &localscribe_assistant::SummaryError) {
        use localscribe_assistant::SummaryError;
        let problem = match error {
            SummaryError::Cancelled => return,
            SummaryError::Io(error) => {
                self.note_io_error(Operation::Summary, error);
                return;
            }
            SummaryError::Deadline => Failure::Deadline,
            SummaryError::Remote(_) => Failure::RemoteService,
            SummaryError::Startup(_) | SummaryError::Generation(_) => Failure::Model,
            SummaryError::Invalid(_) => Failure::InvalidInput,
        };
        self.diagnostics.record(Operation::Summary, problem, None);
    }

    pub(super) fn render_diagnostics(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        div().flex().flex_col().gap_2()
            .child(div().id("diagnostics-heading").role(Role::Heading).aria_level(3).aria_label("Diagnostics").child("Diagnostics"))
            .child(div().text_sm().child(locale.pick(
                "Diagnostic files on this device track when recording and summary stages change and which categories of errors occur.",
                "Les fichiers de diagnostic sur cet appareil retracent les étapes de l’enregistrement et de la génération du résumé, ainsi que les catégories d’erreurs rencontrées.",
            )))
            .child(div().flex().flex_wrap().gap_2()
                .child(button("open-diagnostics-folder", locale.pick("Open diagnostics folder", "Ouvrir le dossier de diagnostics").into(), Reader::show_diagnostics_folder, cx))
                .child(button("copy-last-diagnostic", locale.pick("Copy last error", "Copier la dernière erreur").into(), Reader::copy_last_diagnostic, cx)))
    }

    fn show_diagnostics_folder(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = folder()
            && fs::create_dir_all(&path).is_ok()
        {
            cx.reveal_path(&path);
        } else {
            self.status = language(cx)
                .pick(
                    "Could not open the diagnostics folder.",
                    "Impossible d’ouvrir le dossier de diagnostics.",
                )
                .into();
            cx.notify();
        }
    }

    fn copy_last_diagnostic(&mut self, cx: &mut Context<Self>) {
        let locale = language(cx);
        self.status = if let Some(incident) = &self.diagnostics.latest {
            cx.write_to_clipboard(ClipboardItem::new_string(incident.report(&app_version())));
            locale.pick("Copied the support report.", "Rapport de diagnostic copié.")
        } else {
            locale.pick(
                "No recent error to copy.",
                "Aucune erreur récente à copier.",
            )
        }
        .into();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_captures_operation_and_category_without_free_text() {
        let root = tempfile::tempdir().unwrap();
        let supplied_error = io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Private notebook / sample transcript",
        );
        let incident = Incident {
            timestamp: 1_800_000_000,
            operation: Operation::OpenFolder,
            problem: supplied_error.kind().into(),
            os_code: supplied_error.raw_os_error(),
        };
        write_incident(root.path().to_owned(), &incident).unwrap();
        let bytes = fs::read_to_string(root.path().join("last-error.json")).unwrap();
        assert!(bytes.contains("accessDenied"));
        assert!(!bytes.contains("Private notebook"));
        let restored: Incident = serde_json::from_str(&bytes).unwrap();
        assert!(restored.report("0.1.0").contains("OpenFolder"));
    }
}
