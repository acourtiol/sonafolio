use crate::{Reader, appearance::language, button, text_entry::TextEntry};
use gpui::{AnyElement, Context, Entity, PathPromptOptions, Role, div, prelude::*};
use serde::{Deserialize, Serialize};
use sonafolio_app_updates::{Check, Offer};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Settings {
    source: String,
    channel: String,
    check_at_startup: bool,
    download_automatically: bool,
}

struct SourceEditor {
    source: Entity<TextEntry>,
    channel: Entity<TextEntry>,
}

enum Work {
    Check,
    Download(Offer),
    Apply(Offer),
}

#[derive(Default)]
struct Transfer {
    cancelled: AtomicBool,
    received: AtomicU64,
}

struct Job {
    transfer: Arc<Transfer>,
    total_bytes: Option<u64>,
    applying: bool,
}

enum Outcome {
    Checked(Check),
    Downloaded(Offer),
    Applying,
}

pub(super) struct AppUpdates {
    pub settings: Settings,
    installed: Option<String>,
    editor: Option<SourceEditor>,
    job: Option<Job>,
    result: Option<Check>,
    message: String,
}

impl AppUpdates {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            installed: sonafolio_app_updates::installed_version(),
            editor: None,
            job: None,
            result: None,
            message: String::new(),
        }
    }

    fn version(&self) -> &str {
        self.installed
            .as_deref()
            .unwrap_or(env!("CARGO_PKG_VERSION"))
    }

    pub fn applying(&self) -> bool {
        self.job.as_ref().is_some_and(|job| job.applying)
    }

    pub fn close_editor(&mut self) {
        if self.editor.take().is_some() {
            self.message.clear();
        }
    }
}

impl Drop for AppUpdates {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.transfer.cancelled.store(true, Ordering::Relaxed);
        }
    }
}

impl Reader {
    pub(super) fn check_for_updates_at_startup(&mut self, cx: &mut Context<Self>) {
        self.start_runtime_updates(cx);
        if self.app_updates.settings.check_at_startup
            && !self.app_updates.settings.source.is_empty()
            && sonafolio_app_updates::platform_supported()
        {
            self.check_app_updates(cx);
        }
    }

    pub(super) fn render_app_updates(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !sonafolio_app_updates::platform_supported() {
            return None;
        }
        let updates = &self.app_updates;
        let locale = language(cx);

        let heading = locale.text("app-updates");
        let version = updates.version();
        let mut section = div()
            .id("app-updates-settings")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("app-updates-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(heading)
                    .child(heading),
            )
            .child({
                let version =
                    locale.message("current-version", &[("version", (version).to_string())]);
                div()
                    .id("current-app-version")
                    .role(Role::Label)
                    .aria_label(version.clone())
                    .text_sm()
                    .child(version)
            });
        if let Some(editor) = &updates.editor {
            return Some(
                section
                    .child(
                        div()
                            .text_sm()
                            .child(locale.text("choose-a-release-folder-or-https-address")),
                    )
                    .child(editor.source.clone())
                    .child(editor.channel.clone())
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(button(
                                "browse-app-feed",
                                locale.text("browse-for-release-folder").into(),
                                Reader::choose_app_release_folder,
                                cx,
                            ))
                            .child(button(
                                "save-app-feed",
                                locale.text("save-update-source").into(),
                                Reader::save_app_release_source,
                                cx,
                            ))
                            .child(button(
                                "cancel-app-feed-edit",
                                locale.text("cancel").into(),
                                |reader, cx| {
                                    reader.app_updates.close_editor();
                                    cx.notify();
                                },
                                cx,
                            )),
                    )
                    .child(self.render_update_status(cx))
                    .into_any_element(),
            );
        }

        if updates.settings.source.is_empty() {
            return Some(
                section
                    .child(button(
                        "choose-app-feed",
                        locale.text("choose-release-source").into(),
                        Reader::edit_app_release_source,
                        cx,
                    ))
                    .into_any_element(),
            );
        }

        let channel = if updates.settings.channel.is_empty() {
            locale.text("default-channel")
        } else {
            &updates.settings.channel
        };
        section = section.child(
            div()
                .text_sm()
                .child(format!("{} · {channel}", updates.settings.source)),
        );
        if updates.job.is_none() {
            let mut actions = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(button(
                    "check-app-update",
                    locale.text("check-for-updates").into(),
                    Reader::check_app_updates,
                    cx,
                ))
                .child(button(
                    "edit-app-feed",
                    locale.text("edit-release-source").into(),
                    Reader::edit_app_release_source,
                    cx,
                ));
            if let Some(result) = updates
                .result
                .as_ref()
                .filter(|result| result.offer.is_some() && updates.installed.is_some())
            {
                actions = if result.staged {
                    actions.child(button(
                        "apply-app-update",
                        locale.text("restart-and-apply").into(),
                        Reader::apply_app_update,
                        cx,
                    ))
                } else {
                    actions.child(button(
                        "download-app-update",
                        locale.text("download-update").into(),
                        Reader::download_app_update,
                        cx,
                    ))
                };
            }
            section = section.child(actions).child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(crate::controls::switch(
                        "check-app-update-at-startup",
                        locale.text("check-for-updates-at-startup"),
                        updates.settings.check_at_startup,
                        |reader, _, cx| reader.toggle_update_preference(false, cx),
                        cx,
                    ))
                    .when(updates.installed.is_some(), |panel| {
                        panel.child(crate::controls::switch(
                            "automatic-app-update-download",
                            locale.text("download-updates-automatically"),
                            updates.settings.download_automatically,
                            |reader, _, cx| reader.toggle_update_preference(true, cx),
                            cx,
                        ))
                    }),
            );
        } else {
            section = section.child(button(
                "cancel-app-update-work",
                locale.text("cancel").into(),
                |reader, cx| {
                    if let Some(job) = &reader.app_updates.job {
                        job.transfer.cancelled.store(true, Ordering::Relaxed);
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        Some(
            section
                .child(self.render_update_status(cx))
                .into_any_element(),
        )
    }

    pub(super) fn render_update_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let updates = &self.app_updates;
        let locale = language(cx);
        let message = if let Some(job) = &updates.job {
            if job.applying {
                locale
                    .text("verifying-the-update-before-restart")
                    .to_owned()
            } else if job.transfer.cancelled.load(Ordering::Relaxed) {
                locale.text("cancelling").to_owned()
            } else if let Some(total) = job.total_bytes {
                let percent = job
                    .transfer
                    .received
                    .load(Ordering::Relaxed)
                    .saturating_mul(100)
                    / total.max(1);
                locale.message("downloading-update", &[("percent", (percent).to_string())])
            } else {
                locale.text("checking-for-updates").to_owned()
            }
        } else if !updates.message.is_empty() {
            updates.message.clone()
        } else if let Some(result) = &updates.result {
            match &result.offer {
                Some(offer) if result.staged => {
                    let version = offer.version();
                    locale.message(
                        "sonafolio-is-ready-to-install",
                        &[("version", (version).to_string())],
                    )
                }
                Some(offer) if updates.installed.is_some() => {
                    let version = offer.version();
                    locale.message(
                        "sonafolio-is-available",
                        &[("version", (version).to_string())],
                    )
                }
                Some(offer) => {
                    let version = offer.version();
                    locale.message(
                        "sonafolio-is-available-use-the-installer-from",
                        &[("version", (version).to_string())],
                    )
                }
                None => locale.text("sonafolio-is-up-to-date-on-this").to_owned(),
            }
        } else {
            String::new()
        };
        div()
            .id("app-update-status")
            .role(Role::Status)
            .aria_label(message.clone())
            .text_sm()
            .child(message)
    }

    fn edit_app_release_source(&mut self, cx: &mut Context<Self>) {
        if self.app_updates.job.is_some() {
            return;
        }
        let settings = &self.app_updates.settings;
        let source = cx.new(|cx| {
            TextEntry::localized_with_value(
                cx.focus_handle(),
                "https-address-or-release-folder",
                &settings.source,
            )
        });
        let channel = cx.new(|cx| {
            TextEntry::localized_with_value(
                cx.focus_handle(),
                "update-channel-optional",
                &settings.channel,
            )
        });
        self.app_updates.editor = Some(SourceEditor { source, channel });
        self.app_updates.message.clear();
        cx.notify();
    }

    fn choose_app_release_folder(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.app_updates.editor else {
            return;
        };
        let source = editor.source.clone();
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(language(cx).text("choose-release-folder").into()),
        });
        cx.spawn(async move |reader, cx| {
            if let Ok(Ok(Some(paths))) = selection.await
                && let Some(path) = paths.first()
            {
                _ = reader.update(cx, |reader, cx| {
                    if reader
                        .app_updates
                        .editor
                        .as_ref()
                        .is_some_and(|editor| editor.source == source)
                    {
                        source.update(cx, |entry, cx| entry.set_value(&path.to_string_lossy(), cx));
                    }
                });
            }
        })
        .detach();
    }

    fn save_app_release_source(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.app_updates.editor else {
            return;
        };
        let source = editor.source.read(cx).value().trim().to_owned();
        let channel = editor.channel.read(cx).value().trim().to_owned();
        if let Err(error) = sonafolio_app_updates::validate_source(&source, &channel) {
            self.set_update_error(&error, cx);
            return;
        }
        let old = self.app_updates.settings.clone();
        self.app_updates.settings.source = source;
        self.app_updates.settings.channel = channel;
        if self.persist_update_settings(old, cx) {
            self.app_updates.close_editor();
            self.app_updates.result = None;
        }
        cx.notify();
    }

    fn toggle_update_preference(&mut self, download: bool, cx: &mut Context<Self>) {
        if self.app_updates.job.is_some() {
            return;
        }
        let old = self.app_updates.settings.clone();
        if download {
            self.app_updates.settings.download_automatically = !old.download_automatically;
        } else {
            self.app_updates.settings.check_at_startup = !old.check_at_startup;
        }
        self.persist_update_settings(old, cx);
        cx.notify();
    }

    fn persist_update_settings(&mut self, old: Settings, cx: &mut Context<Self>) -> bool {
        if let Err(error) = self.try_save_preferences() {
            self.app_updates.settings = old;
            self.set_update_error(&error, cx);
            return false;
        }
        self.app_updates.message.clear();
        true
    }

    fn set_update_error(&mut self, error: &io::Error, cx: &mut Context<Self>) {
        self.note_io_error(crate::diagnostics::Operation::AppUpdate, error);
        self.app_updates.message = if error.kind() == io::ErrorKind::Interrupted {
            language(cx).text("update-task-cancelled").into()
        } else {
            language(cx).message(
                "could-not-complete-the-update-task",
                &[("error", (error).to_string())],
            )
        };
        cx.notify();
    }

    fn check_app_updates(&mut self, cx: &mut Context<Self>) {
        if self.app_updates.job.is_none() && !self.app_updates.settings.source.is_empty() {
            self.app_updates.result = None;
            self.start_update_work(Work::Check, cx);
        }
    }

    fn download_app_update(&mut self, cx: &mut Context<Self>) {
        if self.app_updates.job.is_none()
            && self.app_updates.installed.is_some()
            && let Some(offer) = self
                .app_updates
                .result
                .as_ref()
                .and_then(|result| result.offer.clone())
        {
            self.start_update_work(Work::Download(offer), cx);
        }
    }

    fn apply_app_update(&mut self, cx: &mut Context<Self>) {
        if self.app_updates.job.is_some() {
            return;
        }
        let Some(offer) = self
            .app_updates
            .result
            .as_ref()
            .filter(|result| result.staged)
            .and_then(|result| result.offer.clone())
        else {
            return;
        };
        if self.loading
            || self.projection_maintenance_busy()
            || self.microphone_test_running()
            || self.recording.busy_with_audio()
            || self.recording.model_guide.testing_models()
            || self.recording.downloading_tools()
            || self.editing_notebook()
            || self.collection_export_running()
            || self.agenda.drive_busy()
            || self.editing_collection()
            || self.global_vocabulary_editor.is_some()
            || self.remote_editor.is_some()
            || !self.can_close_recording(cx)
        {
            self.app_updates.message = language(cx)
                .text("finish-or-cancel-recording-processing-and-editing")
                .into();
            cx.notify();
            return;
        }
        self.start_update_work(Work::Apply(offer), cx);
    }

    fn start_update_work(&mut self, work: Work, cx: &mut Context<Self>) {
        let transfer = Arc::new(Transfer::default());
        let total_bytes = match &work {
            Work::Download(offer) => Some(offer.bytes()),
            _ => None,
        };
        let job = Job {
            transfer: Arc::clone(&transfer),
            total_bytes,
            applying: matches!(&work, Work::Apply(_)),
        };
        self.app_updates.job = Some(job);
        self.app_updates.message.clear();
        let settings = self.app_updates.settings.clone();
        let version = self.app_updates.version().to_owned();
        let task_transfer = Arc::clone(&transfer);
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let outcome = cx
                .background_spawn(async move {
                    match work {
                        Work::Check => sonafolio_app_updates::check(
                            &settings.source,
                            &settings.channel,
                            &version,
                            &task_transfer.cancelled,
                        )
                        .map(Outcome::Checked),
                        Work::Download(offer) => sonafolio_app_updates::download(
                            &offer,
                            &task_transfer.cancelled,
                            &task_transfer.received,
                        )
                        .map(|()| Outcome::Downloaded(offer)),
                        Work::Apply(offer) => {
                            sonafolio_app_updates::apply(&offer, &task_transfer.cancelled)
                                .map(|()| Outcome::Applying)
                        }
                    }
                })
                .await;
            _ = reader.update(cx, |reader, cx| reader.finish_update_work(outcome, cx));
        })
        .detach();
        if total_bytes.is_some() {
            cx.spawn(async move |reader, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                    if !reader
                        .update(cx, |reader, cx| {
                            let active = reader
                                .app_updates
                                .job
                                .as_ref()
                                .is_some_and(|job| Arc::ptr_eq(&job.transfer, &transfer));
                            if active && reader.settings_open {
                                cx.notify();
                            }
                            active
                        })
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    fn finish_update_work(&mut self, outcome: io::Result<Outcome>, cx: &mut Context<Self>) {
        let previous = self.app_updates.job.take();
        match outcome {
            Ok(Outcome::Checked(checked)) => {
                let automatic = self.app_updates.settings.download_automatically
                    && !checked.staged
                    && previous.is_some_and(|job| !job.transfer.cancelled.load(Ordering::Relaxed));
                self.app_updates.result = Some(checked);
                if automatic {
                    self.download_app_update(cx);
                }
            }
            Ok(Outcome::Downloaded(offer)) => {
                self.app_updates.result = Some(Check {
                    offer: Some(offer),
                    staged: true,
                });
            }
            Ok(Outcome::Applying) => cx.quit(),
            Err(error) => {
                if previous.is_some_and(|job| job.applying)
                    && let Some(result) = &mut self.app_updates.result
                {
                    result.staged = false;
                }
                self.set_update_error(&error, cx);
            }
        }
        cx.notify();
    }
}
