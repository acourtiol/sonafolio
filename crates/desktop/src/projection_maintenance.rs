//! Background rebuilding of cached transcript text projections for the open local library.

use crate::{Reader, appearance::language, button};
use gpui::{Context, Role, div, prelude::*};
use sonafolio_notebook::{ProjectionRefreshReport, refresh_all_projections};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, TryRecvError},
    },
    thread,
    time::Duration,
};

#[derive(Default)]
pub(super) struct ProjectionMaintenance {
    job: Option<Arc<Job>>,
}

#[derive(Default)]
struct Job {
    cancelled: AtomicBool,
    progress: Mutex<Progress>,
}

#[derive(Default)]
struct Progress {
    total: usize,
    completed: usize,
    report: Option<ProjectionRefreshReport>,
    error: Option<String>,
}

impl ProjectionMaintenance {
    fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|job| {
            let progress = job
                .progress
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            progress.report.is_none() && progress.error.is_none()
        })
    }
}

impl Drop for ProjectionMaintenance {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.cancelled.store(true, Ordering::Relaxed);
        }
    }
}

impl Reader {
    pub(super) fn projection_maintenance_busy(&self) -> bool {
        self.projection_maintenance.busy()
    }

    pub(super) fn render_projection_maintenance(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let heading = locale.text("transcript-projections");
        let mut section = div()
            .id("projection-maintenance")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("projection-maintenance-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .text_size(gpui::px(16.))
                    .line_height(gpui::px(22.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .aria_label(heading)
                    .child(heading),
            )
            .child(
                div()
                    .text_sm()
                    .child(locale.text("rebuild-the-cached-text-files-for-completed")),
            );

        if self.projection_maintenance_busy() {
            if let Some(job) = &self.projection_maintenance.job {
                let progress = job
                    .progress
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                section = section
                    .child(div().text_sm().child(locale.message(
                        "refreshing-notebooks",
                        &[
                            ("value1", (progress.completed).to_string()),
                            ("value2", (progress.total).to_string()),
                        ],
                    )))
                    .child(button(
                        "cancel-projection-maintenance",
                        locale.text("stop-after-this-notebook").into(),
                        Reader::cancel_projection_maintenance,
                        cx,
                    ));
            }
        } else {
            section = section.when_some(self.local_recordings_path(), |section, root| {
                section.child(button(
                    "refresh-all-projections",
                    locale.text("refresh-all-notebooks").into(),
                    move |reader, cx| reader.start_projection_maintenance(root.clone(), cx),
                    cx,
                ))
            });
            if self.local_recordings_path().is_none() {
                section = section.child(
                    div()
                        .text_sm()
                        .child(locale.text("open-a-local-recordings-folder-to-refresh")),
                );
            }
        }

        if let Some(job) = &self.projection_maintenance.job {
            let progress = job
                .progress
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(report) = progress.report {
                let message = if report.cancelled {
                    locale.message(
                        "stopped-after-of-notebooks-refreshed-failed",
                        &[
                            ("value1", (report.completed).to_string()),
                            ("value2", (report.total).to_string()),
                            ("value3", (report.refreshed).to_string()),
                            ("value4", (report.failed).to_string()),
                        ],
                    )
                } else {
                    locale.message(
                        "finished-notebooks-refreshed-failed",
                        &[
                            ("value1", (report.refreshed).to_string()),
                            ("value2", (report.failed).to_string()),
                        ],
                    )
                };
                section = section.child(
                    div()
                        .id("projection-maintenance-result")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .text_sm()
                        .child(message),
                );
            } else if let Some(error) = &progress.error {
                let message = locale.message(
                    "could-not-refresh-notebook-projections",
                    &[("error", (error).to_string())],
                );
                section = section.child(
                    div()
                        .id("projection-maintenance-error")
                        .role(Role::Alert)
                        .aria_label(message.clone())
                        .text_sm()
                        .child(message),
                );
            }
        }

        section
    }

    fn start_projection_maintenance(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if self.projection_maintenance_busy() {
            return;
        }
        let job = Arc::new(Job::default());
        self.projection_maintenance.job = Some(Arc::clone(&job));
        let (sender, receiver) = mpsc::sync_channel(1);
        let worker_job = Arc::clone(&job);
        let spawn = thread::Builder::new()
            .name("sonafolio-projection-refresh".into())
            .spawn(move || {
                let result =
                    refresh_all_projections(&root, &worker_job.cancelled, |completed, total| {
                        let mut progress = worker_job
                            .progress
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        progress.completed = completed;
                        progress.total = total;
                    });
                let _ = sender.send(result);
            });
        if let Err(error) = spawn {
            job.progress
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .error = Some(error.to_string());
            cx.notify();
            return;
        }

        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let update = reader.update(cx, |reader, cx| {
                    let current = reader
                        .projection_maintenance
                        .job
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &job));
                    if !current {
                        return true;
                    }
                    match receiver.try_recv() {
                        Ok(Ok(report)) => {
                            job.progress
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .report = Some(report);
                            cx.notify();
                            true
                        }
                        Ok(Err(error)) => {
                            job.progress
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner())
                                .error = Some(error.to_string());
                            cx.notify();
                            true
                        }
                        Err(TryRecvError::Disconnected) => {
                            job.progress
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner())
                                .error =
                                Some("The background refresh stopped unexpectedly.".into());
                            cx.notify();
                            true
                        }
                        Err(TryRecvError::Empty) => {
                            cx.notify();
                            false
                        }
                    }
                });
                if !matches!(update, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn cancel_projection_maintenance(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.projection_maintenance.job {
            job.cancelled.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }
}
