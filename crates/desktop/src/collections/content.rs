use super::{CollectionEdit, LibraryTools, Reader, TextEntry, button, language};
pub(super) use crate::vocabulary_editor::{VocabularyEditor, VocabularyScope};
use gpui::{Context, Entity, div, prelude::*};
use localscribe_notebook::matters::{self, Matter, MatterRosterMember, RosterChange};

pub(super) struct PeopleEditor {
    id: Option<String>,
    name: Entity<TextEntry>,
    role: Entity<TextEntry>,
    confirm_remove: bool,
}

impl PeopleEditor {
    fn new(member: Option<&MatterRosterMember>, cx: &mut Context<Reader>) -> Self {
        Self {
            id: member.map(|member| member.id.clone()),
            name: cx.new(|cx| {
                TextEntry::with_value(
                    cx.focus_handle(),
                    language(cx).pick("Full name", "Nom complet"),
                    member.map_or("", |member| &member.name),
                )
            }),
            role: cx.new(|cx| {
                TextEntry::with_value(
                    cx.focus_handle(),
                    language(cx).pick("Role (optional)", "Rôle (facultatif)"),
                    member
                        .and_then(|member| member.role.as_deref())
                        .unwrap_or_default(),
                )
            }),
            confirm_remove: false,
        }
    }

    pub fn render(&self, matter: &Matter, cx: &mut Context<Reader>) -> impl IntoElement {
        let t = language(cx);
        let mut panel = div()
            .id("edit-collection-people")
            .flex()
            .flex_col()
            .gap_3()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .child(div().text_sm().child(matter.name.clone()));
        if self.confirm_remove {
            let name = matter
                .roster
                .iter()
                .find(|member| Some(&member.id) == self.id.as_ref())
                .map_or("", |member| &member.name);
            return panel
                .child(t.pick(
                    format!("Remove {name} from the collection?"),
                    format!("Retirer {name} de la collection ?"),
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
                            "confirm-remove-person",
                            t.pick("Remove person", "Retirer la personne").into(),
                            Reader::remove_collection_person,
                            cx,
                        ))
                        .child(button(
                            "cancel-remove-person",
                            t.pick("Cancel", "Annuler").into(),
                            Reader::toggle_remove_collection_person,
                            cx,
                        )),
                );
        }
        let mut actions = div().flex().flex_wrap().gap_2().child(button(
            "save-collection-person",
            if self.id.is_some() {
                t.pick("Save person", "Enregistrer la personne")
            } else {
                t.pick("Add person", "Ajouter une personne")
            }
            .into(),
            Reader::save_collection_person,
            cx,
        ));
        if self.id.is_some() {
            actions = actions.child(button(
                "remove-collection-person",
                t.pick("Remove from collection", "Retirer de la collection")
                    .into(),
                Reader::toggle_remove_collection_person,
                cx,
            ));
        }
        actions = actions.child(button(
            "back-from-people",
            t.pick("Back", "Retour").into(),
            Reader::close_collection_editor,
            cx,
        ));
        panel = panel
            .child(self.name.clone())
            .child(self.role.clone())
            .child(actions);
        if matter.roster.is_empty() {
            return panel.child(t.pick(
                "No people in this collection yet.",
                "Aucune personne dans cette collection.",
            ));
        }
        for (index, member) in matter.roster.iter().enumerate() {
            let id = member.id.clone();
            let label = match &member.role {
                Some(role) if !role.is_empty() => format!("{} · {role}", member.name),
                _ => member.name.clone(),
            };
            panel = panel.child(button(
                ("edit-collection-person", index),
                label,
                move |reader, cx| reader.choose_collection_person(&id, cx),
                cx,
            ));
        }
        panel
    }
}

impl Reader {
    pub(super) fn edit_collection_people(&mut self, cx: &mut Context<Self>) {
        if !self.loading
            && let Some(LibraryTools::Collections(tool)) = &mut self.tools
            && tool.selected.is_some()
        {
            tool.edit = Some(CollectionEdit::People(PeopleEditor::new(None, cx)));
            tool.message.clear();
            cx.notify();
        }
    }

    fn choose_collection_person(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.loading
            && let Some(LibraryTools::Collections(tool)) = &mut self.tools
            && let Some(member) = tool
                .selected
                .as_ref()
                .and_then(|selected| selected.matter.roster.iter().find(|member| member.id == id))
        {
            tool.edit = Some(CollectionEdit::People(PeopleEditor::new(Some(member), cx)));
            tool.message.clear();
            cx.notify();
        }
    }

    fn toggle_remove_collection_person(&mut self, cx: &mut Context<Self>) {
        if !self.loading
            && let Some(LibraryTools::Collections(tool)) = &mut self.tools
            && let Some(CollectionEdit::People(editor)) = &mut tool.edit
            && editor.id.is_some()
        {
            editor.confirm_remove = !editor.confirm_remove;
            cx.notify();
        }
    }

    fn remove_collection_person(&mut self, cx: &mut Context<Self>) {
        let Some((matter, editor)) = self.people_editor() else {
            return;
        };
        let Some(id) = editor.id.clone().filter(|_| editor.confirm_remove) else {
            return;
        };
        let expected = matter.clone();
        self.run_collection(
            language(cx).pick("Removing person…", "Retrait de la personne…"),
            move |root| {
                matters::update_roster_member(&root, &expected, RosterChange::Remove { id: &id })
            },
            apply_matter,
            cx,
        );
    }

    fn save_collection_person(&mut self, cx: &mut Context<Self>) {
        let Some((matter, editor)) = self.people_editor() else {
            return;
        };
        let expected = matter.clone();
        let id = editor.id.clone();
        let name = editor.name.read(cx).value().trim().to_owned();
        let role = editor.role.read(cx).value().trim().to_owned();
        self.run_collection(
            language(cx).pick("Saving person…", "Enregistrement de la personne…"),
            move |root| {
                let role = (!role.is_empty()).then_some(role.as_str());
                let change = match &id {
                    Some(id) => RosterChange::Edit {
                        id,
                        name: &name,
                        role,
                    },
                    None => RosterChange::Add { name: &name, role },
                };
                matters::update_roster_member(&root, &expected, change)
            },
            apply_matter,
            cx,
        );
    }

    fn people_editor(&self) -> Option<(&Matter, &PeopleEditor)> {
        let Some(LibraryTools::Collections(tool)) = &self.tools else {
            return None;
        };
        let Some(CollectionEdit::People(editor)) = &tool.edit else {
            return None;
        };
        Some((&tool.selected.as_ref()?.matter, editor))
    }

    pub(super) fn edit_collection_vocabulary(&mut self, cx: &mut Context<Self>) {
        if !self.loading
            && let Some(LibraryTools::Collections(tool)) = &mut self.tools
            && let Some(selected) = &tool.selected
        {
            tool.edit = Some(CollectionEdit::Vocabulary(VocabularyEditor::new(
                VocabularyScope::Collection,
                selected.matter.vocabulary.clone(),
                cx,
            )));
            tool.message.clear();
            cx.notify();
        }
    }

    pub(crate) fn save_collection_vocabulary(&mut self, cx: &mut Context<Self>) {
        let Some(LibraryTools::Collections(tool)) = &self.tools else {
            return;
        };
        let (Some(CollectionEdit::Vocabulary(editor)), Some(selected)) =
            (&tool.edit, &tool.selected)
        else {
            return;
        };
        let id = selected.matter.id.clone();
        let baseline = editor.baseline.clone();
        let edited = editor.vocabulary.clone();
        self.run_collection(
            language(cx).pick("Saving vocabulary…", "Enregistrement du vocabulaire…"),
            move |root| {
                matters::edit_vocabulary(&root, &id, |current| {
                    localscribe_notebook::vocabulary::learning::apply_editor_changes(
                        current, &baseline, &edited,
                    )
                })
            },
            apply_matter,
            cx,
        );
    }

    pub(crate) fn cancel_collection_vocabulary(&mut self, cx: &mut Context<Self>) {
        self.close_collection_editor(cx);
    }

    pub(crate) fn collection_vocabulary_editor_mut(&mut self) -> Option<&mut VocabularyEditor> {
        if self.loading {
            return None;
        }
        let Some(LibraryTools::Collections(tool)) = &mut self.tools else {
            return None;
        };
        let Some(CollectionEdit::Vocabulary(editor)) = &mut tool.edit else {
            return None;
        };
        Some(editor)
    }
}

fn apply_matter(tool: &mut super::CollectionTool, matter: Matter) {
    if let Some(selected) = &mut tool.selected {
        selected.matter = matter;
    }
    tool.edit = None;
}
