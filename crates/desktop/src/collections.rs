//! Organize related recordings in the shared Matter file format.
mod clip_audio;
mod content;
mod follow_up;

use super::{
    Reader,
    assistant::SummaryOrigin,
    button,
    library_tools::{LibraryTools, session_label},
    text_entry::TextEntry,
};
use crate::appearance::language;
use gpui::{Context, Entity, Focusable, Role, Window, div, prelude::*};
use sonafolio_notebook::{
    Notebook, NotebookListing,
    matters::{self, MatterDetails, MatterIndexEntry, MatterWithSessions},
};
use std::{io, path::PathBuf};

pub(super) struct CollectionTool {
    root: PathBuf,
    entries: Vec<MatterIndexEntry>,
    selected: Option<MatterWithSessions>,
    edit: Option<CollectionEdit>,
    show_archived: bool,
    message: String,
}

// The recording picker saves each assignment immediately. The details form saves on submit.
enum CollectionEdit {
    Details(DetailsForm),
    Recordings(Vec<NotebookListing>),
    People(content::PeopleEditor),
    Vocabulary(content::VocabularyEditor),
    FollowUp(follow_up::FollowUp),
}

struct DetailsForm {
    name: Entity<TextEntry>,
    reference: Entity<TextEntry>,
    description: Entity<TextEntry>,
    focus: bool,
}

impl CollectionTool {
    pub(super) fn summary_paths(&self) -> Vec<PathBuf> {
        self.selected.as_ref().map_or_else(Vec::new, |selected| {
            selected
                .sessions
                .iter()
                .map(|listing| listing.path.clone())
                .collect()
        })
    }

    pub fn render(&self, reader: &Reader, cx: &mut Context<Reader>) -> impl IntoElement {
        let title = match &self.edit {
            Some(CollectionEdit::Details(_)) if self.selected.is_none() => {
                language(cx).pick("New collection", "Nouvelle collection")
            }
            Some(CollectionEdit::Details(_)) => {
                language(cx).pick("Edit collection", "Modifier la collection")
            }
            Some(CollectionEdit::Recordings(_)) => {
                language(cx).pick("Choose recordings", "Choisir les enregistrements")
            }
            Some(CollectionEdit::People(_)) => {
                language(cx).pick("Collection people", "Personnes de la collection")
            }
            Some(CollectionEdit::Vocabulary(_)) => {
                language(cx).pick("Collection vocabulary", "Vocabulaire de la collection")
            }
            Some(CollectionEdit::FollowUp(_)) => {
                language(cx).pick("Project follow-up", "Suivi du projet")
            }
            None => "Collections",
        };
        let mut panel = div().flex().flex_col().min_h_0().flex_1().gap_3().child(
            div()
                .id("collections-heading")
                .role(Role::Heading)
                .aria_level(2)
                .text_2xl()
                .child(title),
        );
        if !self.message.is_empty() {
            panel = panel.child(
                div()
                    .id("collections-message")
                    .role(Role::Status)
                    .text_sm()
                    .child(self.message.clone()),
            );
        }
        panel = panel.child(reader.render_collection_export(cx));
        if reader.collection_export_running() {
            return panel;
        }
        if let Some(CollectionEdit::Details(editor)) = &self.edit {
            return panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(language(cx).pick("Name", "Nom"))
                    .child(editor.name.clone())
                    .child(language(cx).pick("Reference (optional)", "Référence (facultative)"))
                    .child(editor.reference.clone())
                    .child(language(cx).pick("Description (optional)", "Description (facultative)"))
                    .child(editor.description.clone())
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(button(
                                "collection-save",
                                language(cx).pick("Save", "Enregistrer").into(),
                                Reader::save_collection_details,
                                cx,
                            ))
                            .child(button(
                                "collection-cancel",
                                language(cx).pick("Cancel", "Annuler").into(),
                                Reader::close_collection_editor,
                                cx,
                            )),
                    ),
            );
        }
        if let Some(CollectionEdit::FollowUp(view)) = &self.edit {
            return panel.child(view.render(cx));
        }
        if let Some(selected) = &self.selected {
            if let Some(CollectionEdit::Recordings(choices)) = &self.edit {
                return panel.child(self.render_recording_picker(selected, choices, cx));
            }
            if let Some(CollectionEdit::People(editor)) = &self.edit {
                return panel.child(editor.render(&selected.matter, cx));
            }
            if let Some(CollectionEdit::Vocabulary(editor)) = &self.edit {
                return panel.child(editor.render(cx));
            }
            return panel.child(self.render_collection(selected, reader, cx));
        }
        panel.child(self.render_index(cx))
    }

    fn render_index(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let mut controls = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(button(
                "collection-close",
                language(cx).pick("Close", "Fermer").into(),
                Reader::close_library_tools,
                cx,
            ))
            .child(button(
                "collection-new",
                language(cx)
                    .pick("New collection", "Nouvelle collection")
                    .into(),
                Reader::edit_collection_details,
                cx,
            ))
            .child(button(
                "rebuild-collection-index",
                language(cx)
                    .pick(
                        "Rebuild collection index",
                        "Reconstruire l’index des collections",
                    )
                    .into(),
                Reader::rebuild_collection_index,
                cx,
            ));
        if self.entries.iter().any(|entry| entry.archived) {
            let label = if self.show_archived {
                language(cx).pick("Hide archived", "Masquer les archives")
            } else {
                language(cx).pick("Show archived", "Afficher les archives")
            };
            controls = controls.child(button(
                "collection-show-archived",
                label.into(),
                Reader::toggle_archived_collections,
                cx,
            ));
        }
        let mut list = div()
            .id("collection-list")
            .flex()
            .flex_col()
            .gap_2()
            .min_h_0()
            .overflow_y_scroll();
        for (index, collection) in self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| self.show_archived || !entry.archived)
        {
            let mut label = collection.name.clone();
            if let Some(reference) = &collection.reference
                && !reference.is_empty()
            {
                label.push_str(&format!(" · {reference}"));
            }
            let count = collection.session_count;
            let unit = if count == 1 {
                language(cx).pick("recording", "enregistrement")
            } else {
                language(cx).pick("recordings", "enregistrements")
            };
            label.push_str(&format!(" · {count} {unit}"));
            if collection.archived {
                label.push_str(language(cx).pick(" · Archived", " · Archivée"));
            }
            list = list.child(button(
                ("collection", index),
                label,
                move |reader, cx| reader.open_collection(index, cx),
                cx,
            ));
        }
        div().flex().flex_col().gap_3().min_h_0()
            .child(language(cx).pick("Group recordings by project, client, or case. Ask questions across the whole collection.", "Regroupez les enregistrements par projet, client ou dossier. Posez des questions sur l’ensemble de la collection."))
            .child(controls)
            .child(list)
    }

    fn render_collection(
        &self,
        selected: &MatterWithSessions,
        reader: &Reader,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let mut actions = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(button(
                "collections-all",
                language(cx)
                    .pick("All collections", "Toutes les collections")
                    .into(),
                Reader::back_to_collections,
                cx,
            ))
            .child(button(
                "collection-edit",
                language(cx).pick("Edit", "Modifier").into(),
                Reader::edit_collection_details,
                cx,
            ));
        let archive_label = if selected.matter.archived {
            language(cx).pick("Restore", "Restaurer")
        } else {
            language(cx).pick("Archive", "Archiver")
        };
        actions = actions.child(button(
            "collection-archive",
            archive_label.into(),
            Reader::toggle_collection_archived,
            cx,
        ));
        let archive_root = self.root.clone();
        let archive_id = selected.matter.id.clone();
        let archive_name = selected
            .matter
            .reference
            .as_deref()
            .filter(|reference| !reference.trim().is_empty())
            .unwrap_or(&selected.matter.name);
        let filename = format!("{}.zip", super::export_dialog::safe_stem(archive_name));
        actions = actions.child(button(
            "export-collection-archive",
            language(cx)
                .pick(
                    "Export collection archive…",
                    "Exporter l’archive de la collection…",
                )
                .into(),
            move |reader, cx| {
                reader.begin_collection_export(
                    archive_root.clone(),
                    archive_id.clone(),
                    filename.clone(),
                    cx,
                )
            },
            cx,
        ));
        if selected.sessions.is_empty() && crate::system_trash::available() {
            let root = self.root.clone();
            let id = selected.matter.id.clone();
            let title = selected.matter.name.clone();
            actions = actions.child(button(
                "trash-unused-collection",
                language(cx)
                    .pick(
                        "Move collection to Trash…",
                        "Mettre la collection à la corbeille…",
                    )
                    .into(),
                move |reader, cx| {
                    reader.confirm_trash_collection(root.clone(), id.clone(), title.clone(), cx)
                },
                cx,
            ));
        }
        if !selected.matter.archived {
            actions = actions
                .child(button(
                    "collection-choose-recordings",
                    language(cx)
                        .pick("Choose recordings", "Choisir les enregistrements")
                        .into(),
                    Reader::choose_collection_recordings,
                    cx,
                ))
                .child(button(
                    "collection-people",
                    language(cx)
                        .pick("Manage people", "Gérer les personnes")
                        .into(),
                    Reader::edit_collection_people,
                    cx,
                ))
                .child(button(
                    "collection-vocabulary",
                    language(cx)
                        .pick("Edit vocabulary", "Modifier le vocabulaire")
                        .into(),
                    Reader::edit_collection_vocabulary,
                    cx,
                ));
        }
        if !selected.sessions.is_empty() {
            actions = actions.child(button(
                "collection-follow-up",
                language(cx)
                    .pick(
                        "Actions, decisions and questions",
                        "Actions, décisions et questions",
                    )
                    .into(),
                Reader::open_project_follow_up,
                cx,
            ));
            let library = self.root.clone();
            let id = selected.matter.id.clone();
            let title = selected.matter.name.clone();
            actions = actions.child(button(
                "collection-ask",
                language(cx)
                    .pick(
                        "Ask across recordings",
                        "Poser une question sur ces enregistrements",
                    )
                    .into(),
                move |reader, cx| {
                    reader.show_matter_chat(library.clone(), id.clone(), title.clone(), cx);
                },
                cx,
            ));
        }
        let mut content = div()
            .id("collection-detail")
            .flex()
            .flex_col()
            .min_h_0()
            .gap_3()
            .overflow_y_scroll()
            .child(div().text_xl().child(selected.matter.name.clone()));
        if let Some(reference) = &selected.matter.reference {
            content = content.child(div().text_sm().child(reference.clone()));
        }
        if let Some(description) = &selected.matter.description {
            content = content.child(div().text_sm().child(description.clone()));
        }
        content = content.child(actions);
        if selected.sessions.is_empty() {
            content = content.child(div().text_sm().child(language(cx).pick(
                "Choose recordings to bring related meetings together.",
                "Choisissez des enregistrements pour regrouper les réunions liées.",
            )));
        }
        for (index, listing) in selected.sessions.iter().enumerate() {
            let shortcut =
                reader.listing_summary_action(listing, index, SummaryOrigin::Collection, cx);
            content = content.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(button(
                        ("collection-session", index),
                        session_label(listing, language(cx)),
                        move |reader, cx| reader.open_collection_session(index, cx),
                        cx,
                    ))
                    .children(shortcut),
            );
        }
        if !selected.matter.roster.is_empty() {
            content = content.child(
                div()
                    .text_base()
                    .child(language(cx).pick("People", "Personnes")),
            );
            for member in &selected.matter.roster {
                let label = match member.role.as_deref().filter(|role| !role.is_empty()) {
                    Some(role) => format!("{} · {role}", member.name),
                    None => member.name.clone(),
                };
                content = content.child(div().text_sm().child(label));
            }
        }
        content
    }

    fn render_recording_picker(
        &self,
        selected: &MatterWithSessions,
        choices: &[NotebookListing],
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let controls = div()
            .flex()
            .gap_2()
            .items_center()
            .child(div().text_xl().child(selected.matter.name.clone()))
            .child(button(
                "collection-done-choosing",
                language(cx).pick("Done", "Terminer").into(),
                Reader::close_collection_editor,
                cx,
            ));
        let mut list = div()
            .id("collection-recordings")
            .flex()
            .flex_col()
            .gap_2()
            .min_h_0()
            .overflow_y_scroll();
        for (index, listing) in choices.iter().enumerate() {
            let linked = selected
                .sessions
                .iter()
                .any(|session| session.path == listing.path);
            let action = if linked {
                language(cx).pick("Remove", "Retirer")
            } else {
                language(cx).pick("Add", "Ajouter")
            };
            let label = format!("{action} · {}", session_label(listing, language(cx)));
            list = list.child(button(
                ("collection-recording", index),
                label,
                move |reader, cx| {
                    reader.set_collection_recording(index, !linked, cx);
                },
                cx,
            ));
        }
        if choices.is_empty() {
            list = list.child(language(cx).pick(
                "Record or import a meeting first.",
                "Enregistrez ou importez d’abord une réunion.",
            ));
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .min_h_0()
            .child(controls)
            .child(list)
    }

    fn set_selected(&mut self, selected: MatterWithSessions) {
        let matter = &selected.matter;
        let entry = MatterIndexEntry {
            id: matter.id.clone(),
            name: matter.name.clone(),
            reference: matter.reference.clone(),
            session_count: u32::try_from(selected.sessions.len()).unwrap_or(u32::MAX),
            archived: matter.archived,
        };
        if let Some(current) = self
            .entries
            .iter_mut()
            .find(|current| current.id == entry.id)
        {
            *current = entry;
        } else {
            self.entries.push(entry);
        }
        self.entries
            .sort_by_cached_key(|entry| entry.name.to_lowercase());
        self.show_archived |= matter.archived;
        self.selected = Some(selected);
    }
}

impl Reader {
    pub(super) fn show_collections(&mut self, cx: &mut Context<Self>) {
        if self.loading
            || self.editing_notebook()
            || self.editing_collection()
            || self.collection_export_running()
        {
            return;
        }
        let Some(root) = self.local_recordings_path() else {
            self.status = language(cx)
                .pick(
                    "Open a local recordings folder to view collections.",
                    "Ouvrez un dossier d’enregistrements local pour consulter ses collections.",
                )
                .into();
            cx.notify();
            return;
        };
        self.tools = Some(LibraryTools::Collections(Box::new(CollectionTool {
            root,
            entries: Vec::new(),
            selected: None,
            edit: None,
            show_archived: false,
            message: String::new(),
        })));
        self.playback = None;
        self.status.clear();
        self.back_to_collections(cx);
    }

    pub(super) fn editing_collection(&self) -> bool {
        matches!(&self.tools, Some(LibraryTools::Collections(tool)) if tool.edit.is_some())
    }

    pub(super) fn editing_collection_details(&self) -> bool {
        matches!(&self.tools, Some(LibraryTools::Collections(tool)) if matches!(tool.edit, Some(CollectionEdit::Details(_))))
    }

    pub(super) fn focus_collection_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(LibraryTools::Collections(tool)) = &mut self.tools
            && let Some(CollectionEdit::Details(form)) = &mut tool.edit
            && form.focus
        {
            form.focus = false;
            window.focus(&form.name.focus_handle(cx), cx);
        }
    }

    fn back_to_collections(&mut self, cx: &mut Context<Self>) {
        if self.collection_export_running() {
            return;
        }
        self.collection_export = Default::default();
        self.run_collection(
            language(cx).pick("Loading collections…", "Chargement des collections…"),
            |root| matters::list(&root),
            |tool, index| {
                tool.selected = None;
                tool.entries = index.matters;
                tool.entries
                    .sort_by_cached_key(|entry| entry.name.to_lowercase());
            },
            cx,
        );
    }

    fn rebuild_collection_index(&mut self, cx: &mut Context<Self>) {
        self.run_collection(
            language(cx).pick(
                "Rebuilding collection index…",
                "Reconstruction de l’index des collections…",
            ),
            |root| matters::rebuild_index(&root),
            |tool, index| {
                tool.entries = index.matters;
                tool.entries
                    .sort_by_cached_key(|entry| entry.name.to_lowercase());
                tool.selected = None;
            },
            cx,
        );
    }

    fn open_collection(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(LibraryTools::Collections(tool)) = &self.tools else {
            return;
        };
        let Some(entry) = tool.entries.get(index) else {
            return;
        };
        let id = entry.id.clone();
        self.collection_export = Default::default();
        self.run_collection(
            language(cx).pick("Opening collection…", "Ouverture de la collection…"),
            move |root| matters::open_with_sessions(&root, &id)?.ok_or_else(collection_missing),
            CollectionTool::set_selected,
            cx,
        );
    }

    fn open_collection_session(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(LibraryTools::Collections(tool)) = &self.tools else {
            return;
        };
        let Some(recording) = tool
            .selected
            .as_ref()
            .and_then(|selected| selected.sessions.get(index))
        else {
            return;
        };
        self.open_tool_session(recording.path.clone(), None, cx);
    }

    fn toggle_archived_collections(&mut self, cx: &mut Context<Self>) {
        if let Some(LibraryTools::Collections(tool)) = &mut self.tools
            && !self.loading
        {
            tool.show_archived = !tool.show_archived;
            cx.notify();
        }
    }

    fn edit_collection_details(&mut self, cx: &mut Context<Self>) {
        if let Some(LibraryTools::Collections(tool)) = &mut self.tools
            && !self.loading
        {
            let matter = tool.selected.as_ref().map(|selected| &selected.matter);
            let name = matter.map(|item| item.name.clone()).unwrap_or_default();
            let reference = matter
                .and_then(|item| item.reference.clone())
                .unwrap_or_default();
            let description = matter
                .and_then(|item| item.description.clone())
                .unwrap_or_default();
            tool.message.clear();
            tool.edit = Some(CollectionEdit::Details(DetailsForm {
                name: cx.new(|cx| {
                    TextEntry::with_value(
                        cx.focus_handle(),
                        language(cx).pick("Project, client, or case", "Projet, client ou dossier"),
                        name,
                    )
                }),
                reference: cx.new(|cx| {
                    TextEntry::with_value(
                        cx.focus_handle(),
                        language(cx).pick("Reference", "Référence"),
                        reference,
                    )
                }),
                description: cx
                    .new(|cx| TextEntry::with_value(cx.focus_handle(), "Description", description)),
                focus: true,
            }));
            cx.notify();
        }
    }

    pub(super) fn save_collection_details(&mut self, cx: &mut Context<Self>) {
        let Some(LibraryTools::Collections(tool)) = &self.tools else {
            return;
        };
        let Some(CollectionEdit::Details(form)) = &tool.edit else {
            return;
        };
        let name = form.name.read(cx).value().trim().to_owned();
        let optional = |text: &Entity<TextEntry>| {
            let value = text.read(cx).value().trim().to_owned();
            (!value.is_empty()).then_some(value)
        };
        let details = MatterDetails {
            name,
            reference: optional(&form.reference),
            description: optional(&form.description),
        };
        let expected = tool
            .selected
            .as_ref()
            .map(|selected| selected.matter.clone());
        self.run_collection(
            language(cx).pick("Saving collection…", "Enregistrement de la collection…"),
            move |root| match expected {
                Some(expected) => matters::update_details(&root, &expected, &details),
                None => matters::create(&root, &details),
            },
            |tool, matter| {
                let sessions = tool
                    .selected
                    .take()
                    .map(|selected| selected.sessions)
                    .unwrap_or_default();
                tool.set_selected(MatterWithSessions { matter, sessions });
                tool.edit = None;
            },
            cx,
        );
    }

    fn toggle_collection_archived(&mut self, cx: &mut Context<Self>) {
        let Some(LibraryTools::Collections(tool)) = &self.tools else {
            return;
        };
        let Some(matter) = tool.selected.as_ref().map(|selected| &selected.matter) else {
            return;
        };
        let id = matter.id.clone();
        let archive = !matter.archived;
        self.run_collection(
            language(cx).pick("Updating collection…", "Mise à jour de la collection…"),
            move |root| matters::set_archived(&root, &id, archive),
            |tool, matter| {
                let sessions = tool
                    .selected
                    .take()
                    .map(|selected| selected.sessions)
                    .unwrap_or_default();
                tool.set_selected(MatterWithSessions { matter, sessions });
            },
            cx,
        );
    }

    pub(super) fn remove_trashed_collection(&mut self, id: &str) {
        if let Some(LibraryTools::Collections(tool)) = &mut self.tools {
            tool.entries.retain(|entry| entry.id != id);
            tool.selected = None;
            tool.edit = None;
            tool.message.clear();
        }
    }

    fn choose_collection_recordings(&mut self, cx: &mut Context<Self>) {
        self.run_collection(
            language(cx).pick(
                "Finding completed recordings…",
                "Recherche des enregistrements terminés…",
            ),
            |root| Notebook::discover(&root),
            |tool, choices| {
                tool.edit = Some(CollectionEdit::Recordings(choices));
            },
            cx,
        );
    }

    fn set_collection_recording(&mut self, index: usize, linked: bool, cx: &mut Context<Self>) {
        let Some(LibraryTools::Collections(tool)) = &self.tools else {
            return;
        };
        let Some(selected) = &tool.selected else {
            return;
        };
        let Some(CollectionEdit::Recordings(choices)) = &tool.edit else {
            return;
        };
        let Some(recording) = choices.get(index).cloned() else {
            return;
        };
        let id = selected.matter.id.clone();
        self.run_collection(
            language(cx).pick("Saving recordings…", "Mise à jour des enregistrements…"),
            move |root| {
                let warning = matters::set_session_membership(&root, &recording.path, &id, linked)?;
                Ok((recording, warning))
            },
            move |tool, (recording, warning)| {
                if let Some(mut selected) = tool.selected.take() {
                    selected
                        .sessions
                        .retain(|session| session.path != recording.path);
                    if linked {
                        selected.sessions.push(recording);
                        selected.sessions.sort_by(|a, b| {
                            b.started_at_utc
                                .cmp(&a.started_at_utc)
                                .then(a.path.cmp(&b.path))
                        });
                    }
                    tool.set_selected(selected);
                }
                tool.message = warning.unwrap_or_default();
            },
            cx,
        );
    }

    fn close_collection_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(LibraryTools::Collections(tool)) = &mut self.tools
            && !self.loading
        {
            tool.edit = None;
            tool.message.clear();
            cx.notify();
        }
    }

    fn run_collection<T: Send + 'static>(
        &mut self,
        phase: &'static str,
        job: impl FnOnce(PathBuf) -> io::Result<T> + Send + 'static,
        apply: impl FnOnce(&mut CollectionTool, T) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.loading {
            return;
        }
        let Some(LibraryTools::Collections(tool)) = &mut self.tools else {
            return;
        };
        let root = tool.root.clone();
        tool.message = phase.to_owned();
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async move { job(root) }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if let Some(LibraryTools::Collections(tool)) = &mut reader.tools {
                    tool.message.clear();
                    match result {
                        Ok(result) => apply(tool, result),
                        Err(error) => tool.message = error.to_string(),
                    }
                }
                reader.refresh_listing_summaries(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

fn collection_missing() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "This collection is no longer available.",
    )
}
