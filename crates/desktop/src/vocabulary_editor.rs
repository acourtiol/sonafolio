use super::{Reader, button, text_entry::TextEntry};
use crate::appearance::language;
use gpui::{Context, Entity, Role, div, prelude::*};
use localscribe_notebook::{
    matters::MatterVocabulary,
    vocabulary::{learning::apply_editor_changes, store::VocabularyStore},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum VocabularyScope {
    Collection,
    Global,
}

pub(super) struct VocabularyEditor {
    pub(super) scope: VocabularyScope,
    pub(super) baseline: MatterVocabulary,
    pub(super) vocabulary: MatterVocabulary,
    term: Entity<TextEntry>,
    heard: Entity<TextEntry>,
    replace: Entity<TextEntry>,
}

impl VocabularyEditor {
    pub(super) fn new(
        scope: VocabularyScope,
        vocabulary: MatterVocabulary,
        cx: &mut Context<Reader>,
    ) -> Self {
        Self {
            scope,
            baseline: vocabulary.clone(),
            vocabulary,
            term: cx.new(|cx| {
                TextEntry::localized(cx.focus_handle(), "Name or expression", "Nom ou expression")
            }),
            heard: cx.new(|cx| {
                TextEntry::localized(cx.focus_handle(), "As transcribed", "Tel que transcrit")
            }),
            replace: cx
                .new(|cx| TextEntry::localized(cx.focus_handle(), "Replace with", "Remplacer par")),
        }
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.vocabulary != self.baseline
    }

    pub(super) fn render(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let t = language(cx);
        let (save_id, cancel_id, save_label, cancel_label, save, cancel, add_preferred) =
            match self.scope {
                VocabularyScope::Collection => (
                    "save-collection-vocabulary",
                    "cancel-collection-vocabulary",
                    t.pick("Save vocabulary", "Enregistrer le vocabulaire"),
                    t.pick("Cancel", "Annuler"),
                    Reader::save_collection_vocabulary as fn(&mut Reader, &mut Context<Reader>),
                    Reader::cancel_collection_vocabulary as fn(&mut Reader, &mut Context<Reader>),
                    Reader::add_preferred_vocabulary_term as fn(&mut Reader, &mut Context<Reader>),
                ),
                VocabularyScope::Global => (
                    "save-global-vocabulary",
                    "cancel-global-vocabulary",
                    t.pick("Save changes", "Enregistrer les modifications"),
                    t.pick("Cancel", "Annuler"),
                    Reader::save_global_vocabulary as fn(&mut Reader, &mut Context<Reader>),
                    Reader::cancel_global_vocabulary as fn(&mut Reader, &mut Context<Reader>),
                    Reader::add_preferred_vocabulary_term as fn(&mut Reader, &mut Context<Reader>),
                ),
            };
        let corrections_id = if self.scope == VocabularyScope::Collection {
            "add-collection-correction"
        } else {
            "add-global-correction"
        };
        let remove_correction_id = if self.scope == VocabularyScope::Collection {
            "remove-collection-correction"
        } else {
            "remove-global-correction"
        };
        let mut panel = div()
            .id(match self.scope {
                VocabularyScope::Collection => "edit-collection-vocabulary",
                VocabularyScope::Global => "edit-global-vocabulary",
            })
            .flex()
            .flex_col()
            .gap_3()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(save_id, save_label.into(), save, cx))
                    .child(button(cancel_id, cancel_label.into(), cancel, cx)),
            )
            .child(match self.scope {
                VocabularyScope::Collection => t.pick(
                    "Names and expressions help transcription recognize the words used in this collection.",
                    "Les noms et expressions aident la transcription à reconnaître les mots utilisés dans cette collection.",
                ),
                VocabularyScope::Global => t.pick(
                    "These terms and spelling corrections apply to all recordings on this computer.",
                    "Ces termes et corrections orthographiques s’appliquent à tous les enregistrements sur cet ordinateur.",
                ),
            });
        panel = panel.child(self.term.clone()).child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(button(
                    match self.scope {
                        VocabularyScope::Collection => "add-collection-term",
                        VocabularyScope::Global => "add-global-term",
                    },
                    t.pick("Add term", "Ajouter un terme").into(),
                    move |reader, cx| reader.add_vocabulary_term(false, cx),
                    cx,
                ))
                .child(button(
                    match self.scope {
                        VocabularyScope::Collection => "add-collection-preferred-term",
                        VocabularyScope::Global => "add-global-preferred-term",
                    },
                    t.pick("Prefer this spelling", "Privilégier cette orthographe")
                        .into(),
                    add_preferred,
                    cx,
                )),
        );

        for (preferred, title, items, button_id) in [
            (
                true,
                t.pick("Preferred spellings", "Orthographes privilégiées"),
                &self.vocabulary.preferred_terms,
                match self.scope {
                    VocabularyScope::Collection => "remove-preferred-term",
                    VocabularyScope::Global => "remove-global-preferred-term",
                },
            ),
            (
                false,
                t.pick("Terms", "Termes"),
                &self.vocabulary.terms,
                match self.scope {
                    VocabularyScope::Collection => "remove-term",
                    VocabularyScope::Global => "remove-global-term",
                },
            ),
        ] {
            if items.is_empty() {
                continue;
            }
            let mut list = div().flex().flex_col().gap_2().child(title);
            for (index, item) in items.iter().enumerate() {
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(item.clone())
                        .child(button(
                            (button_id, index),
                            t.pick("Remove", "Retirer").into(),
                            move |reader, cx| reader.remove_vocabulary_term(preferred, index, cx),
                            cx,
                        )),
                );
            }
            panel = panel.child(list);
        }
        panel = panel
            .child(
                div()
                    .id(match self.scope {
                        VocabularyScope::Collection => "vocabulary-corrections",
                        VocabularyScope::Global => "global-vocabulary-corrections",
                    })
                    .role(Role::Heading)
                    .aria_level(3)
                    .child(t.pick("Spelling corrections", "Corrections orthographiques")),
            )
            .child(self.heard.clone())
            .child(self.replace.clone())
            .child(button(
                corrections_id,
                t.pick("Add correction", "Ajouter une correction").into(),
                Reader::add_vocabulary_correction,
                cx,
            ));
        for (index, (heard, replace)) in self.vocabulary.corrections.iter().enumerate() {
            let key = heard.clone();
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(format!("{heard} → {replace}"))
                    .child(button(
                        (remove_correction_id, index),
                        t.pick("Remove", "Retirer").into(),
                        move |reader, cx| reader.remove_vocabulary_correction(&key, cx),
                        cx,
                    )),
            );
        }
        panel
    }
}

impl Reader {
    fn vocabulary_editor_mut(&mut self) -> Option<&mut VocabularyEditor> {
        if self.loading {
            return None;
        }
        if self.global_vocabulary_editor.is_some() {
            self.global_vocabulary_editor.as_mut()
        } else {
            self.collection_vocabulary_editor_mut()
        }
    }

    fn add_vocabulary_term(&mut self, preferred: bool, cx: &mut Context<Self>) {
        let Some(editor) = self.vocabulary_editor_mut() else {
            return;
        };
        let term = editor.term.read(cx).value().trim().to_owned();
        if term.is_empty() {
            return;
        }
        let list = if preferred {
            &mut editor.vocabulary.preferred_terms
        } else {
            &mut editor.vocabulary.terms
        };
        if !list
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&term))
        {
            list.push(term.clone());
        }
        if preferred
            && !editor
                .vocabulary
                .terms
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&term))
        {
            editor.vocabulary.terms.push(term);
        }
        editor.term.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    fn add_preferred_vocabulary_term(&mut self, cx: &mut Context<Self>) {
        self.add_vocabulary_term(true, cx);
    }

    fn remove_vocabulary_term(&mut self, preferred: bool, index: usize, cx: &mut Context<Self>) {
        let Some(editor) = self.vocabulary_editor_mut() else {
            return;
        };
        let list = if preferred {
            &mut editor.vocabulary.preferred_terms
        } else {
            &mut editor.vocabulary.terms
        };
        if index < list.len() {
            let removed = list.remove(index);
            if !preferred {
                editor
                    .vocabulary
                    .preferred_terms
                    .retain(|term| !term.eq_ignore_ascii_case(&removed));
            }
            cx.notify();
        }
    }

    fn add_vocabulary_correction(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.vocabulary_editor_mut() else {
            return;
        };
        let heard = editor.heard.read(cx).value().trim().to_owned();
        let replace = editor.replace.read(cx).value().trim().to_owned();
        if heard.is_empty() || replace.is_empty() {
            return;
        }
        editor
            .vocabulary
            .corrections
            .retain(|term, _| term.to_lowercase() != heard.to_lowercase());
        editor.vocabulary.corrections.insert(heard, replace);
        editor.heard.update(cx, |input, cx| input.clear(cx));
        editor.replace.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    fn remove_vocabulary_correction(&mut self, term: &str, cx: &mut Context<Self>) {
        if let Some(editor) = self.vocabulary_editor_mut() {
            editor.vocabulary.corrections.remove(term);
            cx.notify();
        }
    }

    pub(super) fn edit_global_vocabulary(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.editing_collection() {
            return;
        }
        if self.global_vocabulary_editor.is_some() {
            return;
        }
        self.load_global_vocabulary(cx);
    }

    pub(super) fn retry_global_vocabulary_load(&mut self, cx: &mut Context<Self>) {
        if !self.loading && self.global_vocabulary_editor.is_none() {
            self.load_global_vocabulary(cx);
        }
    }

    fn load_global_vocabulary(&mut self, cx: &mut Context<Self>) {
        match VocabularyStore::local().and_then(|store| store.load()) {
            Ok(vocabulary) => {
                self.global_vocabulary_editor = Some(VocabularyEditor::new(
                    VocabularyScope::Global,
                    vocabulary,
                    cx,
                ));
                self.global_vocabulary_message.clear();
            }
            Err(error) => {
                self.global_vocabulary_message = language(cx).pick(
                    format!("Could not load this computer’s vocabulary. {error}"),
                    format!("Impossible de charger le vocabulaire de cet ordinateur. {error}"),
                );
            }
        }
        cx.notify();
    }

    pub(super) fn save_global_vocabulary(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(editor) = &self.global_vocabulary_editor else {
            return;
        };
        let baseline = editor.baseline.clone();
        let edited = editor.vocabulary.clone();
        self.loading = true;
        self.global_vocabulary_message = language(cx)
            .pick("Saving vocabulary…", "Enregistrement du vocabulaire…")
            .into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    VocabularyStore::local()?
                        .update(|current| apply_editor_changes(current, &baseline, &edited))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(_) => {
                        reader.global_vocabulary_editor = None;
                        reader.global_vocabulary_message.clear();
                        reader.refresh_vocabulary_projection(cx);
                    }
                    Err(error) => {
                        reader.global_vocabulary_message = language(cx).pick(
                            format!("Could not save this computer’s vocabulary. {error}"),
                            format!(
                                "Impossible d’enregistrer le vocabulaire de cet ordinateur. {error}"
                            ),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn reload_global_vocabulary(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.global_vocabulary_editor = None;
        self.global_vocabulary_message.clear();
        self.load_global_vocabulary(cx);
    }

    pub(super) fn cancel_global_vocabulary(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.global_vocabulary_editor = None;
        self.global_vocabulary_message.clear();
        cx.notify();
    }
}
