//! Background rebuilding of cached transcript text projections for the open local library.

use crate::{Reader, appearance::language, button};
use gpui::{Context, Role, div, prelude::*};
use localscribe_notebook::{ProjectionRefreshReport, refresh_all_projections};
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
        let heading = locale.pick("Transcript projections", "Projections de transcription");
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
                    .aria_label(heading)
                    .child(heading),
            )
            .child(div().text_sm().child(locale.pick(
                "Rebuild the cached text files for completed notebooks using the current vocabulary. Original transcripts and edits are preserved.",
                "Reconstruisez les fichiers texte en cache des carnets terminés avec le vocabulaire actuel. Les transcriptions d’origine et les modifications sont conservées.",
            )));

        if self.projection_maintenance_busy() {
            if let Some(job) = &self.projection_maintenance.job {
                let progress = job
                    .progress
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                section = section
                    .child(div().text_sm().child(locale.pick(
                        format!(
                            "Refreshing notebooks: {} / {}",
                            progress.completed, progress.total
                        ),
                        format!(
                            "Actualisation des carnets : {} / {}",
                            progress.completed, progress.total
                        ),
                    )))
                    .child(button(
                        "cancel-projection-maintenance",
                        locale
                            .pick("Stop after this notebook", "Arrêter après ce carnet")
                            .into(),
                        Reader::cancel_projection_maintenance,
                        cx,
                    ));
            }
        } else {
            section = section.when_some(self.local_recordings_path(), |section, root| {
                section.child(button(
                    "refresh-all-projections",
                    locale
                        .pick("Refresh all notebooks", "Actualiser tous les carnets")
                        .into(),
                    move |reader, cx| reader.start_projection_maintenance(root.clone(), cx),
                    cx,
                ))
            });
            if self.local_recordings_path().is_none() {
                section = section.child(div().text_sm().child(locale.pick(
                    "Open a local recordings folder to refresh its notebooks.",
                    "Ouvrez un dossier d’enregistrements local pour actualiser ses carnets.",
                )));
            }
        }

        if let Some(job) = &self.projection_maintenance.job {
            let progress = job
                .progress
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(report) = progress.report {
                let message = if report.cancelled {
                    locale.pick(
                        format!(
                            "Stopped after {} of {} notebooks. {} refreshed, {} failed.",
                            report.completed, report.total, report.refreshed, report.failed
                        ),
                        format!(
                            "Arrêt après {} carnets sur {}. {} actualisés, {} en échec.",
                            report.completed, report.total, report.refreshed, report.failed
                        ),
                    )
                } else {
                    locale.pick(
                        format!(
                            "Finished: {} notebooks refreshed, {} failed.",
                            report.refreshed, report.failed
                        ),
                        format!(
                            "Terminé : {} carnets actualisés, {} en échec.",
                            report.refreshed, report.failed
                        ),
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
                let message = locale.pick(
                    format!("Could not refresh notebook projections. {error}"),
                    format!("Impossible d’actualiser les projections des carnets. {error}"),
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
            .name("localscribe-projection-refresh".into())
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
