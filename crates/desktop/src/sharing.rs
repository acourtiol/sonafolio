use super::{OpenedFolder, Reader, SharedLibrary, button, open_folder, recording};
use crate::appearance::language;
use gpui::{AppContext, Context, PathPromptOptions, Role, div, prelude::*};
use serde::{Deserialize, Serialize};
use sonafolio_library_sync::Library;
use std::{
    io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SharedFolder {
    path: PathBuf,
    library_id: Uuid,
}

impl SharedFolder {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    fn connect(path: PathBuf, local_library: Option<&Path>) -> io::Result<Self> {
        let library = Library::connect(&path, local_library)?;
        Ok(Self {
            path,
            library_id: library.library_id,
        })
    }

    pub(super) fn open(&self) -> io::Result<Library> {
        Library::open_expected(&self.path, self.library_id)
    }

    fn browse(self) -> io::Result<OpenedFolder> {
        let catalog = self.open()?.session_catalog()?;
        Ok(OpenedFolder::Shared(SharedLibrary {
            folder: self,
            revisions: catalog.revisions,
            pending_items: catalog.pending_items,
        }))
    }

    pub(super) fn browse_path(path: &Path) -> io::Result<OpenedFolder> {
        let library = Library::open(path)?;
        let catalog = library.session_catalog()?;
        Ok(OpenedFolder::Shared(SharedLibrary {
            folder: Self {
                path: path.to_owned(),
                library_id: library.library_id,
            },
            revisions: catalog.revisions,
            pending_items: catalog.pending_items,
        }))
    }
}

#[derive(Clone, Copy)]
enum FolderTarget {
    Settings,
    Publish,
}

pub(super) struct PublishDialog {
    source: PathBuf,
    destination: Option<SharedFolder>,
}

impl PublishDialog {
    pub(super) fn render(&self, loading: bool, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let title = locale.text("publish-to-shared-folder");
        let mut actions = crate::controls::action_row();
        if !loading {
            if self.destination.is_some() {
                actions = actions.child(button(
                    "publish-notebook-confirm",
                    locale.text("publish-notebook").into(),
                    Reader::confirm_shared_publish,
                    cx,
                ));
            }
            actions = actions
                .child(button(
                    "publish-notebook-folder",
                    if self.destination.is_some() {
                        locale.text("choose-another-folder")
                    } else {
                        locale.text("choose-folder")
                    }
                    .into(),
                    |reader, cx| reader.choose_shared_folder(FolderTarget::Publish, cx),
                    cx,
                ))
                .child(crate::back_button(
                    "publish-notebook-back",
                    locale.text("back").into(),
                    Reader::close_shared_publish,
                    cx,
                ));
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("publish-notebook-heading")
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(title)
                    .text_2xl()
                    .child(title),
            )
            .child(locale.text("the-shared-copy-includes-the-transcript-saved"))
            .when_some(self.destination.as_ref(), |panel, folder| {
                panel.child(shared_folder_path(locale.text("destination"), &folder.path))
            })
            .child(actions)
    }
}

impl Reader {
    pub(super) fn save_revision_feedback(&mut self, cx: &mut Context<Self>) {
        let (Some(shared), Some(revision)) = (&self.library, &self.shared_revision) else {
            return;
        };
        if self.loading {
            return;
        }
        let folder = shared.folder.clone();
        let (item_id, revision_id) = (revision.item_id, revision.revision_id);
        let text = self.revision_feedback_input.read(cx).value().to_owned();
        if text.trim().is_empty() {
            return;
        }
        self.loading = true;
        let locale = language(cx);
        self.status = locale.text("saving-revision-feedback").into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let submitted = text.clone();
            let result = cx
                .background_spawn(async move {
                    let library = folder.open()?;
                    library.add_revision_feedback(item_id, revision_id, &text)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if reader
                    .shared_revision
                    .as_ref()
                    .map(|revision| revision.revision_id)
                    != Some(revision_id)
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(feedback) => {
                        reader.revision_feedback.push(feedback);
                        reader.revision_feedback_input.update(cx, |input, cx| {
                            if input.value() == submitted {
                                input.clear(cx);
                            }
                        });
                        reader.status = language(cx).text("revision-feedback-saved").into();
                    }
                    Err(error) => {
                        reader.status = language(cx).message(
                            "could-not-save-revision-feedback",
                            &[("error", error.to_string())],
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn update_revision_feedback(
        &mut self,
        feedback: io::Result<Vec<sonafolio_library_sync::RevisionFeedback>>,
        cx: &mut Context<Self>,
    ) {
        match feedback {
            Ok(feedback) => self.revision_feedback = feedback,
            Err(error) => {
                self.status = language(cx).message(
                    "could-not-read-revision-feedback",
                    &[("error", error.to_string())],
                );
            }
        }
    }

    fn refresh_revision_feedback(&mut self, cx: &mut Context<Self>) {
        let (Some(shared), Some(revision)) = (&self.library, &self.shared_revision) else {
            return;
        };
        if self.loading {
            return;
        }
        let folder = shared.folder.clone();
        let revision = revision.revision_id;
        self.loading = true;
        cx.spawn(async move |reader, cx| {
            let feedback = cx
                .background_spawn(async move { folder.open()?.revision_feedback(revision) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if reader
                    .shared_revision
                    .as_ref()
                    .map(|active| active.revision_id)
                    == Some(revision)
                {
                    reader.status.clear();
                    reader.update_revision_feedback(feedback, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_shared_folder_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let mut actions = crate::controls::action_row();
        if !self.loading {
            actions = actions
                .child(button(
                    "configure-shared-notebook-folder",
                    locale.text("choose-shared-notebook-folder").into(),
                    |reader, cx| reader.choose_shared_folder(FolderTarget::Settings, cx),
                    cx,
                ))
                .when(self.shared_folder.is_some(), |actions| {
                    actions.child(button(
                        "forget-shared-notebook-folder",
                        locale.text("disconnect-folder").into(),
                        |reader, cx| reader.save_shared_folder(None, cx),
                        cx,
                    ))
                });
        }
        div()
            .id("shared-notebook-settings")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("shared-notebook-settings-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .text_size(gpui::px(16.))
                    .line_height(gpui::px(22.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(locale.text("shared-notebooks")),
            )
            .when_some(self.shared_folder.as_ref(), |panel, folder| {
                panel.child(shared_folder_path(
                    locale.text("shared-folder"),
                    &folder.path,
                ))
            })
            .child(
                div()
                    .text_sm()
                    .child(locale.text("choose-a-dedicated-folder-synced-by-google")),
            )
            .when_some(
                self.recording
                    .library
                    .as_deref()
                    .and_then(|path| recording::recording_folder_warning(path, locale)),
                |panel, warning| {
                    panel.child(
                        div()
                            .id("recording-folder-sync-warning")
                            .role(Role::Status)
                            .aria_label(warning.clone())
                            .child(warning),
                    )
                },
            )
            .child(actions)
    }

    pub(super) fn open_shared_folder(&mut self, cx: &mut Context<Self>) {
        if let Some(folder) = self.shared_folder.clone() {
            self.browse_shared_folder(folder, cx);
        }
    }

    pub(super) fn refresh_shared_library(&mut self, cx: &mut Context<Self>) {
        if let Some(folder) = self.library.as_ref().map(|shared| shared.folder.clone()) {
            self.browse_shared_folder(folder, cx);
        }
    }

    fn browse_shared_folder(&mut self, folder: SharedFolder, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() || self.editing_collection() {
            return;
        }
        self.loading = true;
        self.status = language(cx).text("loading-shared-notebooks").into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async move { folder.browse() }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                reader.show(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_shared_folder(&mut self, target: FolderTarget, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let local_library = self
            .recording
            .library
            .clone()
            .or_else(|| recording::fallback_library(self.local_recordings_path()));
        let locale = language(cx);
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(locale.text("choose-your-shared-google-drive-folder").into()),
        });
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = match picked.await {
                Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                    Some(path) => {
                        cx.background_spawn(async move {
                            SharedFolder::connect(path, local_library.as_deref()).map(Some)
                        })
                        .await
                    }
                    None => Ok(None),
                },
                Ok(Ok(None)) => Ok(None),
                _ => Err(io::Error::other(
                    locale.text("the-system-folder-picker-could-not-be"),
                )),
            };
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(Some(folder)) => match target {
                        FolderTarget::Settings => reader.save_shared_folder(Some(folder), cx),
                        FolderTarget::Publish => {
                            if let Some(dialog) = reader.shared_publish.as_mut() {
                                dialog.destination = Some(folder);
                            }
                        }
                    },
                    Ok(None) => {}
                    Err(error) => {
                        reader.status = locale.message(
                            "could-not-use-that-shared-folder",
                            &[("error", (error).to_string())],
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_shared_folder(&mut self, folder: Option<SharedFolder>, cx: &mut Context<Self>) {
        let configured = folder.is_some();
        let previous = std::mem::replace(&mut self.shared_folder, folder);
        let locale = language(cx);
        self.status = match self.try_save_preferences() {
            Ok(()) if configured => locale.text("shared-folder-saved").into(),
            Ok(()) => locale.text("shared-folder-removed-from-settings").into(),
            Err(error) => {
                self.shared_folder = previous;
                locale.message(
                    "could-not-save-your-app-settings",
                    &[("error", (error).to_string())],
                )
            }
        };
        cx.notify();
    }

    pub(super) fn publish_shared_copy(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() {
            return;
        }
        let Some(source) = self.local_path.clone() else {
            return;
        };
        self.playback = None;
        self.shared_publish = Some(PublishDialog {
            source,
            destination: self.shared_folder.clone(),
        });
        self.status.clear();
        cx.notify();
    }

    fn close_shared_publish(&mut self, cx: &mut Context<Self>) {
        if !self.loading {
            self.shared_publish = None;
            self.status.clear();
            cx.notify();
        }
    }

    fn confirm_shared_publish(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &self.shared_publish else {
            return;
        };
        let Some(folder) = dialog.destination.clone() else {
            return;
        };
        if self.loading {
            return;
        }
        let source = dialog.source.clone();
        let locale = language(cx);
        self.loading = true;
        self.status = locale.text("publishing-the-completed-notebook").into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { folder.open()?.publish_notebook(&source) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                reader.status = match result {
                    Ok(_) => {
                        reader.shared_publish = None;
                        locale.text("notebook-saved-in-the-shared-folder").into()
                    }
                    Err(error) => locale.message(
                        "could-not-publish-the-notebook",
                        &[("error", (error).to_string())],
                    ),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn download_shared_copy(&mut self, cx: &mut Context<Self>) {
        let (Some(shared), Some(revision)) = (&self.library, &self.shared_revision) else {
            return;
        };
        if self.loading || self.editing_notebook() {
            return;
        }
        let folder = shared.folder.clone();
        let (item, revision) = (revision.item_id, revision.revision_id);
        let locale = language(cx);
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                locale
                    .text("choose-the-local-recording-library-for-your")
                    .into(),
            ),
        });
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let path = match picked.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) => None,
                _ => {
                    _ = reader.update(cx, |reader, cx| {
                        reader.loading = false;
                        reader.status = locale.text("the-system-folder-picker-could-not-be").into();
                        cx.notify();
                    });
                    return;
                }
            };
            let result = if let Some(path) = path {
                _ = reader.update(cx, |reader, cx| {
                    reader.status = locale.text("opening-a-local-working-copy").into();
                    cx.notify();
                });
                Some(
                    cx.background_spawn(async move {
                        let copy = folder
                            .open()?
                            .open_or_checkout_notebook(item, revision, &path)?;
                        let opened = open_folder(&copy.path)?;
                        Ok::<_, io::Error>((opened, copy))
                    })
                    .await,
                )
            } else {
                None
            };
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Some(Ok((opened, copy))) => {
                        reader.show(Ok(opened), cx);
                        reader.status = if !copy.existing {
                            locale.text("working-copy-opened-in-your-local-library")
                        } else if copy.parent == revision {
                            locale.text("opened-your-existing-working-copy")
                        } else {
                            locale.text("opened-your-existing-working-copy-based-on")
                        }
                        .into();
                    }
                    Some(Err(error)) => {
                        reader.status = locale.message(
                            "could-not-open-the-working-copy",
                            &[("error", (error).to_string())],
                        );
                    }
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

pub(super) fn render_revision_feedback(
    reader: &Reader,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let locale = language(cx);
    let mut list = div().flex().flex_col().gap_2();
    for item in &reader.revision_feedback {
        let local_time = i64::try_from(item.created_at_unix_ms)
            .ok()
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|time| {
                time.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d, %H:%M")
                    .to_string()
            });
        list = list.child(div().text_sm().child(item.text.clone()).when_some(
            local_time,
            |comment, time| {
                comment.child(
                    div()
                        .text_xs()
                        .text_color(crate::appearance::colors(cx).muted)
                        .child(time),
                )
            },
        ));
    }
    div()
        .id("shared-revision-feedback")
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .mt_4()
        .child(
            div()
                .id("shared-revision-feedback-heading")
                .role(Role::Heading)
                .aria_level(3)
                .text_size(gpui::px(16.))
                .line_height(gpui::px(22.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(locale.text("revision-feedback")),
        )
        .child(
            div()
                .text_sm()
                .child(locale.text("revision-feedback-shared-with-folder")),
        )
        .child(reader.revision_feedback_input.clone())
        .child(
            crate::controls::action_row()
                .child(button(
                    "save-revision-feedback",
                    locale.text("save-feedback").into(),
                    Reader::save_revision_feedback,
                    cx,
                ))
                .child(button(
                    "refresh-revision-feedback",
                    locale.text("refresh").into(),
                    Reader::refresh_revision_feedback,
                    cx,
                )),
        )
        .child(
            list.max_h(gpui::px(180.))
                .id("shared-revision-feedback-list")
                .overflow_y_scroll(),
        )
}

fn shared_folder_path(label: &str, path: &Path) -> impl IntoElement {
    let path = path.to_string_lossy().into_owned();
    div()
        .id("shared-folder-path")
        .role(Role::Status)
        .aria_label(format!("{label}, {path}"))
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_sm().child(label.to_owned()))
        .child(
            div()
                .min_w_0()
                .whitespace_nowrap()
                .text_ellipsis_start()
                .child(path),
        )
}
