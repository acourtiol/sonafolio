use super::{Reader, button, text_entry::TextEntry};
use crate::appearance::language;
use gpui::{Context, Entity, Role, div, prelude::*};
use sonafolio_notebook::{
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
    corrections: bool,
    hint: Option<&'static str>,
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
            corrections: false,
            hint: None,
            term: cx.new(|cx| TextEntry::localized(cx.focus_handle(), "name-or-expression")),
            heard: cx.new(|cx| TextEntry::localized(cx.focus_handle(), "as-transcribed")),
            replace: cx.new(|cx| TextEntry::localized(cx.focus_handle(), "replace-with")),
        }
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.vocabulary != self.baseline
    }

    pub(super) fn render(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let t = language(cx);
        let p = crate::appearance::colors(cx);
        let collection = self.scope == VocabularyScope::Collection;
        let mut panel = div()
            .id(if collection {
                "edit-collection-vocabulary"
            } else {
                "edit-global-vocabulary"
            })
            .flex()
            .flex_col()
            .gap_3()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll();
        let mut modes = gpui_base::RadioGroup::new("vocabulary-mode")
            .aria_label(t.text("vocabulary"))
            .axis(gpui::Axis::Horizontal)
            .flex()
            .items_center()
            .gap_2();
        for (index, key) in ["vocab-words", "vocab-corrections"].into_iter().enumerate() {
            let corrections = index == 1;
            modes = modes.child(crate::controls::radio(
                ("vocabulary-mode-option", index),
                t.text(key),
                self.corrections == corrections,
                move |r, c| {
                    if let Some(editor) = r.vocabulary_editor_mut() {
                        editor.corrections = corrections;
                        editor.hint = None;
                        c.notify();
                    }
                },
                cx,
            ));
        }
        let mut header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(modes)
            .child(crate::controls::help(
                "vocabulary-help",
                t.text(if collection {
                    "names-and-expressions-help-transcription-recognize-the"
                } else {
                    "these-terms-and-spelling-corrections-apply-to"
                }),
                cx,
            ));
        if collection || self.is_dirty() {
            header = header
                .child(div().flex_1())
                .when(self.is_dirty(), |row| {
                    row.child(crate::workspace::primary(
                        "vocabulary-save",
                        t.text("save").into(),
                        move |r, c| {
                            if collection {
                                r.save_collection_vocabulary(c)
                            } else {
                                r.save_global_vocabulary(c)
                            }
                        },
                        cx,
                    ))
                })
                .child(button(
                    "vocabulary-cancel",
                    t.text(if self.is_dirty() { "cancel" } else { "done" })
                        .into(),
                    move |r, c| {
                        if collection {
                            r.cancel_collection_vocabulary(c)
                        } else {
                            r.cancel_global_vocabulary(c)
                        }
                    },
                    cx,
                ));
        }
        panel = panel
            .child(header)
            .child(
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child(t.text(if self.corrections {
                        "vocab-correction-example"
                    } else {
                        "vocab-word-example"
                    })),
            );
        let field =
            |input: &Entity<TextEntry>| div().flex_1().min_w(gpui::px(135.)).child(input.clone());
        let mut inputs = div()
            .id("vocabulary-inputs")
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .on_key_down(cx.listener(|r, e: &gpui::KeyDownEvent, _, c| {
                if e.keystroke.key == "enter" {
                    r.add_vocabulary_entry(c);
                    c.stop_propagation();
                }
            }));
        inputs = if self.corrections {
            inputs
                .child(field(&self.heard))
                .child(t.text("correction-link"))
                .child(field(&self.replace))
        } else {
            inputs.child(field(&self.term))
        };
        panel = panel.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(inputs.flex_1().min_w_0())
                .child(button(
                    "vocab-add",
                    t.text("add").into(),
                    Reader::add_vocabulary_entry,
                    cx,
                )),
        );
        if let Some(hint) = self.hint {
            panel = panel.child(
                div()
                    .id("vocab-feedback")
                    .role(Role::Status)
                    .text_sm()
                    .text_color(p.warning)
                    .child(t.text(hint)),
            );
        }
        let row = || {
            div()
                .flex()
                .items_center()
                .gap_2()
                .py_1()
                .border_b_1()
                .border_color(p.border)
                .text_sm()
        };
        let cell = |text: &str| div().flex_1().min_w_0().child(text.to_owned());
        let mut list = div().flex().flex_col();
        if self.corrections {
            for (index, (heard, replace)) in self.vocabulary.corrections.iter().enumerate() {
                let key = heard.clone();
                list = list.child(
                    row()
                        .child(cell(heard))
                        .child(t.text("correction-link"))
                        .child(cell(replace))
                        .child(
                            crate::secondary_button(
                                ("vocab-remove-correction", index),
                                t.text("remove").into(),
                                move |r, c| {
                                    if let Some(editor) = r.vocabulary_editor_mut() {
                                        editor.vocabulary.corrections.remove(&key);
                                        editor.hint = None;
                                        c.notify();
                                    }
                                },
                                cx,
                            )
                            .accessibility_label(format!(
                                "{} {heard} {} {replace}",
                                t.text("remove"),
                                t.text("correction-link")
                            )),
                        ),
                );
            }
        } else {
            for (index, term) in self.vocabulary.terms.iter().enumerate() {
                let preferred = self
                    .vocabulary
                    .preferred_terms
                    .iter()
                    .any(|entry| entry.eq_ignore_ascii_case(term));
                let label = t.text(if preferred {
                    "vocab-unstar"
                } else {
                    "vocab-star"
                });
                let star = crate::workspace::action(
                    ("vocab-star", index),
                    format!("{label}, {term}"),
                    move |r, c| {
                        if let Some(editor) = r.vocabulary_editor_mut() {
                            set_preferred(&mut editor.vocabulary, index, !preferred);
                            editor.hint = None;
                            c.notify();
                        }
                    },
                    cx,
                )
                .flex()
                .items_center()
                .justify_center()
                .size(gpui::px(30.))
                .rounded_md()
                .text_color(if preferred { p.accent } else { p.muted })
                .hover(|s| s.bg(p.selected))
                .focus_visible(|s| s.bg(p.selected))
                .tooltip(move |_, c| c.new(|_| crate::workspace::Tooltip(label.into())).into())
                .child(if preferred { "★" } else { "☆" });
                list = list.child(
                    row().child(star).child(cell(term)).child(
                        crate::secondary_button(
                            ("vocab-remove", index),
                            t.text("remove").into(),
                            move |r, c| {
                                if let Some(editor) = r.vocabulary_editor_mut()
                                    && index < editor.vocabulary.terms.len()
                                {
                                    set_preferred(&mut editor.vocabulary, index, false);
                                    editor.vocabulary.terms.remove(index);
                                    editor.hint = None;
                                    c.notify();
                                }
                            },
                            cx,
                        )
                        .accessibility_label(format!("{} {term}", t.text("remove"))),
                    ),
                );
            }
        }
        panel.child(list)
    }
}

fn set_preferred(vocabulary: &mut MatterVocabulary, index: usize, preferred: bool) {
    if let Some(term) = vocabulary.terms.get(index) {
        vocabulary
            .preferred_terms
            .retain(|entry| !entry.eq_ignore_ascii_case(term));
        if preferred {
            vocabulary.preferred_terms.push(term.clone());
        }
    }
}

fn add_word(vocabulary: &mut MatterVocabulary, term: &str) -> Result<(), &'static str> {
    let term = term.trim();
    if term.is_empty() {
        return Err("vocab-word-required");
    }
    if vocabulary
        .terms
        .iter()
        .any(|existing| existing.to_lowercase() == term.to_lowercase())
    {
        return Err("vocab-duplicate");
    }
    vocabulary.terms.push(term.to_owned());
    let index = vocabulary.terms.len() - 1;
    set_preferred(vocabulary, index, true);
    Ok(())
}

fn add_correction(
    vocabulary: &mut MatterVocabulary,
    heard: &str,
    replace: &str,
) -> Result<(), &'static str> {
    let (heard, replace) = (heard.trim(), replace.trim());
    if heard.is_empty() || replace.is_empty() || heard == replace {
        return Err("vocab-correction-required");
    }
    vocabulary
        .corrections
        .retain(|term, _| term.to_lowercase() != heard.to_lowercase());
    vocabulary
        .corrections
        .insert(heard.to_owned(), replace.to_owned());
    Ok(())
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

    fn add_vocabulary_entry(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.vocabulary_editor_mut() else {
            return;
        };
        let result = if editor.corrections {
            add_correction(
                &mut editor.vocabulary,
                editor.heard.read(cx).value(),
                editor.replace.read(cx).value(),
            )
        } else {
            add_word(&mut editor.vocabulary, editor.term.read(cx).value())
        };
        editor.hint = result.err();
        if result.is_ok() {
            if editor.corrections {
                editor.heard.update(cx, |field, c| field.clear(c));
                editor.replace.update(cx, |field, c| field.clear(c));
            } else {
                editor.term.update(cx, |field, c| field.clear(c));
            }
        }
        cx.notify();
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
                self.global_vocabulary_message = language(cx).message(
                    "could-not-load-this-computer-s-vocabulary",
                    &[("error", (error).to_string())],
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
        self.global_vocabulary_message = language(cx).text("saving-vocabulary").into();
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
                    Ok(saved) => {
                        if let Some(editor) = reader.global_vocabulary_editor.as_mut() {
                            editor.baseline = saved.clone();
                            editor.vocabulary = saved;
                            editor.hint = None;
                        }
                        reader.global_vocabulary_message.clear();
                        reader.refresh_vocabulary_projection(cx);
                    }
                    Err(error) => {
                        reader.global_vocabulary_message = language(cx).message(
                            "could-not-save-this-computer-s-vocabulary",
                            &[("error", (error).to_string())],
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
        if let Some(editor) = self.global_vocabulary_editor.as_mut() {
            editor.vocabulary = editor.baseline.clone();
            editor.hint = None;
        }
        self.global_vocabulary_message.clear();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_word_with_optional_preference() {
        let mut v = MatterVocabulary::default();
        add_word(&mut v, "  Northstar ").unwrap();
        assert!(add_word(&mut v, "NORTHSTAR").is_err());
        assert_eq!(v.terms, ["Northstar"]);
        assert_eq!(v.preferred_terms, v.terms);
        set_preferred(&mut v, 0, false);
        assert!(v.preferred_terms.is_empty());
        assert_eq!(v.terms, ["Northstar"]);
    }
    #[test]
    fn correction_preserves_casing_and_replaces_the_existing_rule() {
        let mut v = MatterVocabulary::default();
        assert!(add_correction(&mut v, "same", "same").is_err());
        assert!(add_correction(&mut v, "", "text").is_err());
        add_correction(&mut v, "gpui", "Gpui").unwrap();
        add_correction(&mut v, " Gpui ", "GPUI").unwrap();
        assert_eq!(v.corrections.len(), 1);
        assert_eq!(v.corrections["Gpui"], "GPUI");
        assert!(v.terms.is_empty());
    }
}
