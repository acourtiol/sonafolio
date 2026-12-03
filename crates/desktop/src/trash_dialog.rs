use crate::{OpenedFolder, Reader, appearance::language, button, local_library::LocalLibrary};
use gpui::{Context, Role, div, prelude::*};
use std::path::PathBuf;

#[derive(Clone)]
pub(super) enum TrashTarget {
    Recording {
        root: PathBuf,
        path: PathBuf,
        id: String,
        title: String,
    },
    Collection {
        root: PathBuf,
        id: String,
        title: String,
    },
}

impl TrashTarget {
    fn title(&self) -> &str {
        match self {
            Self::Recording { title, .. } | Self::Collection { title, .. } => title,
        }
    }
}

impl Reader {
    pub(super) fn reveal_notebook_folder(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = &self.local_path {
            cx.reveal_path(path);
        }
    }

    pub(super) fn confirm_trash_recording(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.recording.busy_with_audio() || self.editing_notebook() {
            return;
        }
        let (Some(root), Some(path), Some(book)) = (
            self.notebook_library_path(),
            self.local_path.clone(),
            self.notebook.as_ref(),
        ) else {
            return;
        };
        self.trash_target = Some(TrashTarget::Recording {
            root,
            path,
            id: book.id.clone(),
            title: book.title.clone(),
        });
        self.playback = None;
        self.status.clear();
        cx.notify();
    }

    pub(super) fn confirm_trash_collection(
        &mut self,
        root: PathBuf,
        id: String,
        title: String,
        cx: &mut Context<Self>,
    ) {
        if self.loading || self.recording.busy_with_audio() || self.editing_collection() {
            return;
        }
        self.trash_target = Some(TrashTarget::Collection { root, id, title });
        self.status.clear();
        cx.notify();
    }

    pub(super) fn render_trash_confirmation(
        &self,
        target: &TrashTarget,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let heading = match target {
            TrashTarget::Recording { .. } => locale.pick(
                "Move recording to Trash?",
                "Mettre l’enregistrement à la corbeille ?",
            ),
            TrashTarget::Collection { .. } => locale.pick(
                "Move collection to Trash?",
                "Mettre la collection à la corbeille ?",
            ),
        };
        let explanation = match target {
            TrashTarget::Recording { .. } => locale.pick(
                "The local recording folder, its audio, transcripts, and notes will go to your system Trash. You can restore the folder from there.",
                "Le dossier local de l’enregistrement, son audio, ses transcriptions et ses notes iront dans la corbeille du système. Vous pourrez les restaurer depuis la corbeille.",
            ),
            TrashTarget::Collection { .. } => locale.pick(
                "Only the unused collection folder will go to your system Trash. Recordings must be removed from this collection first.",
                "Seul le dossier de la collection inutilisée ira dans la corbeille. Retirez d’abord les enregistrements de cette collection.",
            ),
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("trash-confirmation-heading")
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(heading)
                    .text_2xl()
                    .child(heading),
            )
            .child(div().text_lg().child(target.title().to_owned()))
            .child(div().text_sm().child(explanation))
            .when(!self.loading, |panel| {
                panel.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
                            "confirm-move-to-trash",
                            locale.pick("Move to Trash", "Mettre à la corbeille").into(),
                            Reader::apply_trash,
                            cx,
                        ))
                        .child(button(
                            "cancel-move-to-trash",
                            locale.pick("Cancel", "Annuler").into(),
                            |reader, cx| {
                                reader.trash_target = None;
                                cx.notify();
                            },
                            cx,
                        )),
                )
            })
    }

    fn apply_trash(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.trash_target.clone().filter(|_| !self.loading) else {
            return;
        };
        let mover = crate::system_trash::move_to_trash;
        self.loading = true;
        self.status = language(cx)
            .pick("Moving to Trash…", "Mise à la corbeille…")
            .into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async move {
                match job {
                    TrashTarget::Recording { root, path, id, .. } => {
                        let warning = localscribe_notebook::trash_session(&root, &path, &id, mover)?;
                        let library = LocalLibrary::open(root);
                        Ok::<_, std::io::Error>((Some(library), warning))
                    }
                    TrashTarget::Collection { root, id, .. } => {
                        let warning = localscribe_notebook::matters::trash_unassigned(&root, &id, mover)?;
                        Ok((None, warning))
                    }
                }
            }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                let target = reader.trash_target.take();
                let locale = language(cx);
                match result {
                    Ok((library, warning)) => {
                        if let Some(library) = library {
                            reader.notebook = None;
                            reader.local_path = None;
                            reader.show(library.map(OpenedFolder::Local), cx);
                        } else if let Some(TrashTarget::Collection { id, .. }) = target {
                            reader.remove_trashed_collection(&id);
                        }
                        reader.status = match warning {
                            None => locale.pick("Moved to Trash.", "Mis à la corbeille.").into(),
                            Some(error) => locale.pick(
                                format!("Moved to Trash. The collection index needs attention. {error}"),
                                format!("Mis à la corbeille. L’index des collections doit être vérifié. {error}"),
                            ),
                        };
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                        reader.status = locale.pick("Trash operation cancelled.", "Mise à la corbeille annulée.").into();
                    }
                    Err(error) => {
                        reader.note_io_error(crate::diagnostics::Operation::Trash, &error);
                        reader.status = locale.pick(format!("Could not move to Trash. {error}"), format!("Impossible de mettre à la corbeille. {error}"));
                    }
                }
                cx.notify();
            });
        }).detach();
    }
}
