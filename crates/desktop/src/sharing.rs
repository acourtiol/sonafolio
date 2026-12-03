use super::{OpenedFolder, Reader, SharedLibrary, button, open_folder, recording};
use crate::appearance::language;
use gpui::{AppContext, Context, PathPromptOptions, Role, div, prelude::*};
use localscribe_library_sync::Library;
use serde::{Deserialize, Serialize};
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
        let title = locale.pick(
            "Publish to shared folder",
            "Publier dans le dossier partagé",
        );
        let mut actions = div().flex().flex_wrap().gap_2();
        if !loading {
            if self.destination.is_some() {
                actions = actions.child(button(
                    "publish-notebook-confirm",
                    locale.pick("Publish notebook", "Publier le carnet").into(),
                    Reader::confirm_shared_publish,
                    cx,
                ));
            }
            actions = actions
                .child(button(
                    "publish-notebook-folder",
                    if self.destination.is_some() {
                        locale.pick("Choose another folder", "Choisir un autre dossier")
                    } else {
                        locale.pick("Choose folder", "Choisir un dossier")
                    }
                    .into(),
                    |reader, cx| reader.choose_shared_folder(FolderTarget::Publish, cx),
                    cx,
                ))
                .child(button(
                    "publish-notebook-back",
                    locale.pick("Back", "Retour").into(),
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
            .child(locale.pick(
                "The shared copy includes the transcript, saved notes, and any retained audio, original imports, slides, or assistant work.",
                "La copie partagée comprend la transcription, les notes enregistrées et les éléments conservés parmi l’audio, les fichiers importés d’origine, les diapositives et le travail de l’assistant.",
            ))
            .when_some(self.destination.as_ref(), |panel, folder| {
                panel.child(shared_folder_path(
                    locale.pick("Destination", "Destination"),
                    &folder.path,
                ))
            })
            .child(actions)
    }
}

impl Reader {
    pub(super) fn render_shared_folder_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let mut actions = div().flex().flex_wrap().gap_2();
        if !self.loading {
            actions = actions
                .child(button(
                    "configure-shared-notebook-folder",
                    locale
                        .pick(
                            "Choose shared notebook folder",
                            "Choisir le dossier des carnets partagés",
                        )
                        .into(),
                    |reader, cx| reader.choose_shared_folder(FolderTarget::Settings, cx),
                    cx,
                ))
                .when(self.shared_folder.is_some(), |actions| {
                    actions.child(button(
                        "forget-shared-notebook-folder",
                        locale.pick("Forget folder", "Oublier le dossier").into(),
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
                    .child(locale.pick("Shared notebooks", "Carnets partagés")),
            )
            .when_some(self.shared_folder.as_ref(), |panel, folder| {
                panel.child(shared_folder_path(
                    locale.pick("Shared folder", "Dossier partagé"),
                    &folder.path,
                ))
            })
            .child(div().text_sm().child(locale.pick(
                "Choose a dedicated folder synced by Google Drive. Set up the same shared folder on each computer.",
                "Choisissez un dossier dédié synchronisé par Google Drive. Configurez le même dossier partagé sur chaque ordinateur.",
            )))
            .when_some(self.recording.library.as_deref().and_then(|path| recording::recording_folder_warning(path, locale)), |panel, warning| {
                panel.child(div().id("recording-folder-sync-warning").role(Role::Status).aria_label(warning.clone()).child(warning))
            })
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
        self.status = language(cx)
            .pick(
                "Loading shared notebooks…",
                "Chargement des carnets partagés…",
            )
            .into();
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
            prompt: Some(
                locale
                    .pick(
                        "Choose your shared Google Drive folder",
                        "Choisir le dossier partagé Google Drive",
                    )
                    .into(),
            ),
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
                _ => Err(io::Error::other(locale.pick(
                    "The system folder picker could not be opened.",
                    "Impossible d’ouvrir le sélecteur de dossiers.",
                ))),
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
                        reader.status = locale.pick(
                            format!("Could not use that shared folder. {error}"),
                            format!("Impossible d’utiliser ce dossier partagé. {error}"),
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
            Ok(()) if configured => locale
                .pick("Shared folder saved.", "Dossier partagé enregistré.")
                .into(),
            Ok(()) => locale
                .pick(
                    "Shared folder removed from Settings.",
                    "Dossier partagé retiré des paramètres.",
                )
                .into(),
            Err(error) => {
                self.shared_folder = previous;
                locale.pick(
                    format!("Could not save your app settings. {error}"),
                    format!("Impossible d’enregistrer les paramètres de l’application. {error}"),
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
        self.status = locale
            .pick(
                "Publishing the completed notebook…",
                "Publication du carnet terminé…",
            )
            .into();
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
                        locale
                            .pick(
                                "Notebook saved in the shared folder.",
                                "Carnet enregistré dans le dossier partagé.",
                            )
                            .into()
                    }
                    Err(error) => locale.pick(
                        format!("Could not publish the notebook. {error}"),
                        format!("Impossible de publier le carnet. {error}"),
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
                    .pick(
                        "Choose the local recording library for your working copy",
                        "Choisir la bibliothèque locale pour la copie de travail",
                    )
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
                        reader.status = locale
                            .pick(
                                "The system folder picker could not be opened.",
                                "Impossible d’ouvrir le sélecteur de dossiers.",
                            )
                            .into();
                        cx.notify();
                    });
                    return;
                }
            };
            let result = if let Some(path) = path {
                _ = reader.update(cx, |reader, cx| {
                    reader.status = locale
                        .pick(
                            "Opening a local working copy…",
                            "Ouverture d’une copie de travail locale…",
                        )
                        .into();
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
                            locale.pick(
                                "Working copy opened in your local library.",
                                "Copie de travail ouverte dans la bibliothèque locale.",
                            )
                        } else if copy.parent == revision {
                            locale.pick(
                                "Opened your existing working copy.",
                                "Votre copie de travail existante est ouverte.",
                            )
                        } else {
                            locale.pick(
                                "Opened your existing working copy, based on a different shared version.",
                                "Votre copie de travail existante, basée sur une autre version partagée, est ouverte.",
                            )
                        }
                        .into();
                    }
                    Some(Err(error)) => {
                        reader.status = locale.pick(
                            format!("Could not open the working copy. {error}"),
                            format!("Impossible d’ouvrir la copie de travail. {error}"),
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

fn shared_folder_path(label: &str, path: &Path) -> impl IntoElement {
    let path = path.to_string_lossy().into_owned();
    div()
        .id("shared-folder-path")
        .role(Role::Status)
        .aria_label(format!("{label} · {path}"))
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
