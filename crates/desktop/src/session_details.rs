use super::{Reader, button, speech_engines::describe_backend, text_entry::TextEntry};
use crate::appearance::{colors, language};
use gpui::{AnyElement, Context, Entity, Focusable, Role, Window, div, prelude::*};
use sonafolio_notebook::{
    Notebook, SessionDetails, TextChange, archive_session, save_session_details, session_details,
};
use std::io;

mod speakers;
use speakers::SpeakerEditor;

pub(super) struct DetailsEditor {
    expected: SessionDetails,
    title: Entity<TextEntry>,
    description: Entity<TextEntry>,
    tag_input: Entity<TextEntry>,
    shown_description: String,
    medium: String,
    tags: Vec<String>,
    focus_title: bool,
    speakers: Option<SpeakerEditor>,
    attribution_confirmation: Option<SessionDetails>,
}

impl DetailsEditor {
    pub fn render(&self, book: Option<&Notebook>, cx: &mut Context<Reader>) -> AnyElement {
        let locale = language(cx);
        if self.attribution_confirmation.is_some() {
            let message = locale.text("saving-will-change-existing-speaker-labels-in");
            return div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .id("confirm-speaker-labels")
                        .role(Role::Status)
                        .aria_label(message)
                        .child(message),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
                            "confirm-speaker-edits",
                            locale.text("save-speaker-changes").into(),
                            Reader::confirm_details_edit,
                            cx,
                        ))
                        .child(button(
                            "keep-editing-speakers",
                            locale.text("session-details-keep-editing").into(),
                            |reader, cx| {
                                if let Some(editor) = &mut reader.details_editor {
                                    editor.attribution_confirmation = None;
                                    cx.notify();
                                }
                            },
                            cx,
                        )),
                )
                .into_any_element();
        }
        let backend = book.map(|book| book.backend.as_str());
        let mut media = div().flex().flex_wrap().gap_2().items_center();
        for (index, (medium, label)) in [
            ("Teams", "teams"),
            ("Zoom", "zoom"),
            ("Webex", "webex"),
            ("Phone", "phone"),
            ("In-person", "in-person"),
            ("Other", "other"),
        ]
        .into_iter()
        .enumerate()
        {
            if medium == self.medium {
                media = media.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(colors(cx).selected)
                        .child(locale.text(label)),
                );
            } else {
                media = media.child(button(
                    ("details-medium", index),
                    locale.text(label).into(),
                    move |reader, cx| {
                        if let Some(editor) = &mut reader.details_editor {
                            editor.medium = medium.to_owned();
                            cx.notify();
                        }
                    },
                    cx,
                ));
            }
        }
        div()
            .id("details-editor")
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll()
            .child(
                div()
                    .id("details-heading")
                    .role(Role::Heading)
                    .aria_level(2)
                    .map(crate::typography::page)
                    .child(locale.text("session-details")),
            )
            .when_some(
                backend.and_then(|backend| describe_backend(backend, locale)),
                |panel, engine| {
                    panel.child(div().text_sm().child(
                        locale.message("transcription-engine", &[("engine", (engine).to_string())]),
                    ))
                },
            )
            .child(div().child(locale.text("title")))
            .child(self.title.clone())
            .child(div().child(locale.text("description")))
            .child(self.description.clone())
            .child(div().child(locale.text("tags")))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(self.tag_input.clone())
                    .child(button(
                        "details-add-tag",
                        locale.text("add-tag").into(),
                        Reader::add_session_tag,
                        cx,
                    )),
            )
            .child(
                div()
                    .id("details-tags")
                    .role(Role::Group)
                    .aria_label(locale.text("notebook-tags"))
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(self.tags.iter().enumerate().map(|(index, tag)| {
                        let tag = tag.clone();
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(tag.clone())
                            .child(button(
                                ("remove-session-tag", index),
                                locale.message(
                                    "session-details-remove",
                                    &[("tag", (tag).to_string())],
                                ),
                                move |reader, cx| reader.remove_session_tag(&tag, cx),
                                cx,
                            ))
                    })),
            )
            .child(div().child(locale.text("meeting-medium")))
            .child(media)
            .when_some(self.speakers.as_ref(), |panel, speakers| {
                panel.child(speakers.render(cx))
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        "details-save",
                        locale.text("save-changes").into(),
                        Reader::save_details_edit,
                        cx,
                    ))
                    .child(button(
                        "details-cancel",
                        locale.text("cancel").into(),
                        Reader::cancel_details_edit,
                        cx,
                    )),
            )
            .into_any_element()
    }
}

impl Reader {
    pub(super) fn focus_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.details_editor
            && editor.focus_title
        {
            editor.focus_title = false;
            window.focus(&editor.title.focus_handle(cx), cx);
        } else if let Some(speakers) = self
            .details_editor
            .as_mut()
            .and_then(|editor| editor.speakers.as_mut())
        {
            speakers.focus_name(window, cx);
        }
    }

    pub(super) fn open_details_editor(&mut self, cx: &mut Context<Self>) {
        self.open_details_editor_with_suggestion(None, cx);
    }

    pub(crate) fn open_details_editor_with_suggestion(
        &mut self,
        suggestion: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        if self.loading || self.editing_notebook() {
            return;
        }
        let Some(path) = self.local_path.clone() else {
            return;
        };
        let library = self
            .notebook_library_path()
            .or_else(|| self.local_recordings_path());
        let collections = self
            .notebook
            .as_ref()
            .map(|book| book.matter_ids.clone())
            .unwrap_or_default();
        self.loading = true;
        self.playback = None;
        self.status.clear();
        cx.notify();
        let locale = language(cx);
        let requested_path = path.clone();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let details = session_details(&path)?;
                    let roster = speakers::roster_picks(library.as_deref(), &collections);
                    Ok::<_, io::Error>((details, roster))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if reader.local_path.as_ref() != Some(&requested_path) {
                    cx.notify();
                    return;
                }
                match result {
                    Ok((expected, roster)) => {
                        let initial_title = suggestion
                            .as_ref()
                            .filter(|(original, _)| *original == expected.title)
                            .map(|(_, proposed)| proposed.clone())
                            .unwrap_or_else(|| expected.title.clone());
                        let title = cx.new(|cx| {
                            TextEntry::with_value(
                                cx.focus_handle(),
                                locale.text("session-title"),
                                initial_title,
                            )
                        });
                        let description = cx.new(|cx| {
                            TextEntry::with_value(
                                cx.focus_handle(),
                                locale.text("description"),
                                expected.description.clone(),
                            )
                        });
                        let tag_input =
                            cx.new(|cx| TextEntry::localized(cx.focus_handle(), "short-tag"));
                        let speakers = match SpeakerEditor::new(&expected.speakers, roster) {
                            Ok(speakers) => Some(speakers),
                            Err(error) => {
                                reader.status = locale.message(
                                    "could-not-open-the-speaker-list",
                                    &[("error", (error).to_string())],
                                );
                                None
                            }
                        };
                        reader.details_editor = Some(DetailsEditor {
                            medium: expected.medium.clone(),
                            tags: expected.tags.clone(),
                            shown_description: description.read(cx).value().to_owned(),
                            expected,
                            title,
                            description,
                            tag_input,
                            focus_title: true,
                            speakers,
                            attribution_confirmation: None,
                        });
                    }
                    Err(error) => {
                        reader.status =
                            format!("{} {error}", locale.text("could-not-open-session-details"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_details_edit(&mut self, cx: &mut Context<Self>) {
        if !self.loading {
            self.details_editor = None;
            self.status.clear();
            cx.notify();
        }
    }

    pub(super) fn save_details_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.details_editor else {
            return;
        };
        if self.loading || editor.attribution_confirmation.is_some() {
            return;
        }
        let expected = editor.expected.clone();
        let description = editor.description.read(cx).value();
        let updated = SessionDetails {
            title: editor.title.read(cx).value().to_owned(),
            description: if description == editor.shown_description {
                expected.description.clone()
            } else {
                description.to_owned()
            },
            medium: editor.medium.clone(),
            archived: expected.archived,
            tags: editor.tags.clone(),
            speakers: editor.speakers.as_mut().map_or_else(
                || expected.speakers.clone(),
                |speakers| speakers.pending(&expected.speakers, cx),
            ),
        };
        if expected.speakers.changes_attribution(&updated.speakers) {
            editor.attribution_confirmation = Some(updated);
            cx.notify();
            return;
        }
        self.persist_details_edit(expected, updated, cx);
    }

    fn add_session_tag(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.details_editor else {
            return;
        };
        let value = editor.tag_input.read(cx).value().trim().to_owned();
        if value.is_empty()
            || editor
                .tags
                .iter()
                .any(|tag| tag.eq_ignore_ascii_case(&value))
        {
            return;
        }
        if editor.tags.len() < 12 && value.chars().count() <= 32 {
            editor.tags.push(value);
            editor
                .tag_input
                .update(cx, |input, cx| input.set_value("", cx));
            cx.notify();
        }
    }

    fn remove_session_tag(&mut self, tag: &str, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.details_editor {
            editor.tags.retain(|saved| saved != tag);
            cx.notify();
        }
    }

    fn confirm_details_edit(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(editor) = &mut self.details_editor else {
            return;
        };
        let Some(updated) = editor.attribution_confirmation.take() else {
            return;
        };
        let expected = editor.expected.clone();
        self.persist_details_edit(expected, updated, cx);
    }

    fn persist_details_edit(
        &mut self,
        expected: SessionDetails,
        updated: SessionDetails,
        cx: &mut Context<Self>,
    ) {
        self.update_session_meta(
            language(cx).text("session-details-saved"),
            move |path, version| save_session_details(path, version, &expected, &updated),
            cx,
        );
    }

    pub(super) fn toggle_session_archive(&mut self, cx: &mut Context<Self>) {
        if self.editing_notebook() {
            return;
        }
        let Some(book) = &self.notebook else { return };
        let archived = !book.archived;
        let message = if archived {
            language(cx).text("session-moved-to-archive")
        } else {
            language(cx).text("session-restored-to-the-library")
        };
        self.update_session_meta(
            message,
            move |path, version| archive_session(path, version, archived),
            cx,
        );
    }

    fn update_session_meta(
        &mut self,
        success: &'static str,
        save: impl FnOnce(&std::path::Path, &str) -> io::Result<TextChange> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.loading {
            return;
        }
        let (Some(book), Some(path)) = (&self.notebook, self.local_path.clone()) else {
            return;
        };
        let version = book.active_version.clone();
        let selected = self.selected;
        let locale = language(cx);
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { save(&path, &version) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(saved) => {
                        reader.details_editor = None;
                        reader.show_notebook(saved.notebook);
                        reader.select(selected, cx);
                        reader.status = saved.warning.map_or_else(
                            || success.into(),
                            |warning| format!("{success} {warning}"),
                        );
                    }
                    Err(error) => {
                        reader.status =
                            format!("{} {error}", locale.text("could-not-save-session-details"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
