//! Background export of one collection and its finalized notebook sessions.

use crate::{Reader, appearance::language, button};
use gpui::{Context, Role, div, prelude::*};
use sonafolio_notebook::exports::{CollectionArchiveReport, export_collection_archive};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

#[derive(Default)]
pub(super) struct CollectionExport {
    job: Option<Arc<Job>>,
}

#[derive(Default)]
struct Job {
    cancelled: AtomicBool,
    progress: Mutex<Progress>,
}

#[derive(Default)]
struct Progress {
    waiting_for_path: bool,
    total: usize,
    completed: usize,
    result: Option<CollectionArchiveReport>,
    error: Option<String>,
    cancelled: bool,
}

impl CollectionExport {
    fn running(&self) -> bool {
        self.job.as_ref().is_some_and(|job| {
            let progress = job
                .progress
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            progress.result.is_none() && progress.error.is_none() && !progress.cancelled
        })
    }
}

impl Drop for CollectionExport {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.cancelled.store(true, Ordering::Relaxed);
        }
    }
}

impl Reader {
    pub(super) fn collection_export_running(&self) -> bool {
        self.collection_export.running()
    }

    pub(super) fn begin_collection_export(
        &mut self,
        root: PathBuf,
        id: String,
        preferred_filename: String,
        cx: &mut Context<Self>,
    ) {
        if self.collection_export_running() {
            return;
        }
        let job = Arc::new(Job {
            progress: Mutex::new(Progress {
                waiting_for_path: true,
                ..Progress::default()
            }),
            ..Job::default()
        });
        self.collection_export.job = Some(Arc::clone(&job));
        let start_directory = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let picked = cx.prompt_for_new_path(&start_directory, Some(&preferred_filename));
        cx.spawn(async move |reader, cx| {
            let selected = match picked.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) => {
                    finish_cancelled(&job);
                    _ = reader.update(cx, |_, cx| cx.notify());
                    return;
                }
                Ok(Err(error)) => {
                    finish_error(&job, error.to_string());
                    _ = reader.update(cx, |_, cx| cx.notify());
                    return;
                }
                Err(error) => {
                    finish_error(&job, error.to_string());
                    _ = reader.update(cx, |_, cx| cx.notify());
                    return;
                }
            };
            if job.cancelled.load(Ordering::Relaxed) {
                finish_cancelled(&job);
                _ = reader.update(cx, |_, cx| cx.notify());
                return;
            }
            if let Ok(mut progress) = job.progress.lock() {
                progress.waiting_for_path = false;
            }
            let worker_job = Arc::clone(&job);
            let spawn = thread::Builder::new()
                .name("sonafolio-collection-export".into())
                .spawn(move || {
                    let result = export_collection_archive(
                        &root,
                        &id,
                        &selected,
                        &worker_job.cancelled,
                        |completed, total| {
                            let mut progress = worker_job
                                .progress
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            progress.completed = completed;
                            progress.total = total;
                        },
                    );
                    let mut progress = worker_job
                        .progress
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    match result {
                        Ok(report) => progress.result = Some(report),
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                            progress.cancelled = true;
                        }
                        Err(error) => progress.error = Some(error.to_string()),
                    }
                });
            if let Err(error) = spawn {
                finish_error(&job, error.to_string());
                _ = reader.update(cx, |_, cx| cx.notify());
                return;
            }

            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let updated = reader.update(cx, |reader, cx| {
                    let is_current = reader
                        .collection_export
                        .job
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &job));
                    if !is_current {
                        return true;
                    }
                    cx.notify();
                    let progress = job
                        .progress
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    progress.result.is_some() || progress.error.is_some() || progress.cancelled
                });
                if !matches!(updated, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_collection_export(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(job) = &self.collection_export.job else {
            return div().id("collection-export-status");
        };
        let locale = language(cx);
        let progress = job
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut section = div()
            .id("collection-export-status")
            .flex()
            .flex_col()
            .gap_2();
        if progress.waiting_for_path {
            section = section.child(
                div()
                    .text_sm()
                    .child(locale.text("choose-where-to-save-the-collection-archive")),
            );
        } else if job.cancelled.load(Ordering::Relaxed) {
            section = section.child(
                div()
                    .text_sm()
                    .child(locale.text("cancelling-archive-export")),
            );
        } else if progress.result.is_none() && progress.error.is_none() && !progress.cancelled {
            section = section.child(div().text_sm().child(locale.message(
                "exporting-collection-archive-sessions",
                &[
                    ("value1", (progress.completed).to_string()),
                    ("value2", (progress.total).to_string()),
                ],
            )));
            section = section.child(button(
                "cancel-collection-export",
                locale.text("cancel-export").into(),
                Reader::cancel_collection_export,
                cx,
            ));
        }
        if let Some(report) = progress.result {
            let message = locale.message(
                "archive-created-session-s-added-skipped",
                &[
                    ("value1", (report.added).to_string()),
                    ("value2", (report.skipped).to_string()),
                ],
            );
            section = section.child(
                div()
                    .id("collection-export-result")
                    .role(Role::Status)
                    .aria_label(message.clone())
                    .text_sm()
                    .child(message),
            );
        } else if progress.cancelled {
            section = section.child(
                div()
                    .id("collection-export-cancelled")
                    .role(Role::Status)
                    .child(locale.text("export-cancelled-no-archive-was-kept")),
            );
        } else if let Some(error) = &progress.error {
            let message = locale.message(
                "could-not-export-collection-archive",
                &[("error", (error).to_string())],
            );
            section = section.child(
                div()
                    .id("collection-export-error")
                    .role(Role::Alert)
                    .aria_label(message.clone())
                    .text_sm()
                    .child(message),
            );
        }
        section
    }

    fn cancel_collection_export(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.collection_export.job {
            job.cancelled.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }
}

fn finish_cancelled(job: &Job) {
    if let Ok(mut progress) = job.progress.lock() {
        progress.waiting_for_path = false;
        progress.cancelled = true;
    }
}

fn finish_error(job: &Job, error: String) {
    if let Ok(mut progress) = job.progress.lock() {
        progress.waiting_for_path = false;
        progress.error = Some(error);
    }
}
