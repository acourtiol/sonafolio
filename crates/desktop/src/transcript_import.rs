use super::{OpenedFolder, Reader, button};
use crate::{
    appearance::{colors, language},
    text_entry::multiline::MultilineTextInput,
};
use gpui::{AnyElement, Context, Entity, PathPromptOptions, Role, div, prelude::*, px};
use sonafolio_notebook::{
    Notebook,
    calendar_import::{CalendarEvent, import_calendar_event, parse_ics},
    granola_import::{GranolaRow, import_granola_row, parse_granola_csv},
    transcript_import::import_transcript,
};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
};

pub(super) struct TranscriptImport {
    input: Entity<MultilineTextInput>,
    preview: Option<ImportPreview>,
}

enum ImportPreview {
    Granola {
        source_name: String,
        rows: Vec<GranolaRow>,
        selected: usize,
    },
    Calendar {
        source_name: String,
        events: Vec<CalendarEvent>,
        selected: usize,
    },
}

enum PreparedImport {
    Transcript(PathBuf, Box<Notebook>),
    Granola(String, Vec<GranolaRow>),
    Calendar(String, Vec<CalendarEvent>),
}

impl TranscriptImport {
    pub(super) fn new(cx: &mut Context<Reader>) -> Self {
        Self {
            input: cx
                .new(|cx| MultilineTextInput::new(cx.focus_handle(), "Paste transcript text here")),
            preview: None,
        }
    }

    pub(super) fn render(&self, cx: &mut Context<Reader>) -> AnyElement {
        let locale = language(cx);
        if let Some(preview) = &self.preview {
            return self.render_preview(preview, cx).into_any_element();
        }
        div()
            .id("transcript-import-panel")
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(colors(cx).surface)
            .child(
                div()
                    .id("transcript-import-title")
                    .role(Role::Heading)
                    .aria_level(3)
                    .child(locale.text("import-transcript")),
            )
            .child(locale.text("srt-webvtt-text-markdown-granola-csv-and"))
            .child(self.input.clone())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        "transcript-import-file",
                        locale.text("choose-file").into(),
                        Reader::choose_transcript_import_file,
                        cx,
                    ))
                    .child(button(
                        "transcript-import-paste",
                        locale.text("import-pasted-text").into(),
                        Reader::import_pasted_transcript,
                        cx,
                    ))
                    .child(button(
                        "transcript-import-cancel",
                        locale.text("cancel").into(),
                        Reader::cancel_transcript_import,
                        cx,
                    )),
            )
            .into_any_element()
    }

    fn render_preview(
        &self,
        preview: &ImportPreview,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let mut panel = div()
            .id("transcript-import-preview")
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(colors(cx).surface)
            .child(
                div()
                    .id("transcript-import-preview-title")
                    .role(Role::Heading)
                    .aria_level(3)
                    .child(locale.text("choose-one-meeting")),
            );
        match preview {
            ImportPreview::Granola { rows, selected, .. } => {
                let row = &rows[*selected];
                panel = panel
                    .child(locale.message(
                        "granola-row-of",
                        &[
                            ("value1", (selected + 1).to_string()),
                            ("value2", (rows.len()).to_string()),
                        ],
                    ))
                    .child(div().text_lg().child(row.title.clone()))
                    .when(!row.date.is_empty(), |panel| panel.child(row.date.clone()))
                    .when(!row.participants.is_empty(), |panel| {
                        panel.child(format!("Participants: {}", row.participants))
                    })
                    .when(!row.summary.is_empty(), |panel| {
                        panel.child(
                            div()
                                .id("import-summary-preview")
                                .max_h(px(100.))
                                .overflow_y_scroll()
                                .child(preview_text(&row.summary)),
                        )
                    })
                    .when(!row.transcript.is_empty(), |panel| {
                        panel.child(
                            div()
                                .id("import-transcript-preview")
                                .max_h(px(100.))
                                .overflow_y_scroll()
                                .child(preview_text(&row.transcript)),
                        )
                    })
                    .child(locale.text("only-this-meeting-s-transcript-summary-title"))
                    .child(self.preview_controls(*selected, rows.len(), true, cx));
            }
            ImportPreview::Calendar {
                events, selected, ..
            } => {
                let event = &events[*selected];
                panel = panel
                    .child(locale.message(
                        "calendar-event-of",
                        &[
                            ("value1", (selected + 1).to_string()),
                            ("value2", (events.len()).to_string()),
                        ],
                    ))
                    .child(div().text_lg().child(event.title.clone()))
                    .child(event.private_notes())
                    .child(locale.text("this-creates-a-notebook-with-private-event"))
                    .child(self.preview_controls(*selected, events.len(), false, cx));
            }
        }
        panel
    }

    fn preview_controls(
        &self,
        selected: usize,
        total: usize,
        granola: bool,
        cx: &mut Context<Reader>,
    ) -> gpui::Div {
        let locale = language(cx);
        let mut row = div().flex().flex_wrap().gap_2();
        if selected > 0 {
            row = row.child(button(
                "import-preview-previous",
                locale.text("previous").into(),
                move |reader, cx| reader.move_import_selection(-1, cx),
                cx,
            ));
        }
        if selected + 1 < total {
            row = row.child(button(
                "import-preview-next",
                locale.text("next").into(),
                move |reader, cx| reader.move_import_selection(1, cx),
                cx,
            ));
        }
        row = if granola {
            row.child(button(
                "import-preview-selected",
                locale.text("import-this-meeting").into(),
                Reader::import_selected_granola,
                cx,
            ))
        } else {
            row.child(button(
                "import-preview-selected",
                locale.text("save-event-context").into(),
                Reader::import_selected_calendar_event,
                cx,
            ))
        };
        row.child(button(
            "transcript-import-cancel-preview",
            locale.text("cancel").into(),
            Reader::cancel_transcript_import,
            cx,
        ))
    }
}

impl Reader {
    pub(super) fn start_transcript_import(&mut self, cx: &mut Context<Reader>) {
        if self.loading || self.folder_context_busy() || self.editing_notebook() {
            return;
        }
        self.transcript_import = Some(TranscriptImport::new(cx));
        self.status.clear();
        cx.notify();
    }

    pub(super) fn cancel_transcript_import(&mut self, cx: &mut Context<Reader>) {
        if self.loading {
            return;
        }
        self.transcript_import = None;
        cx.notify();
    }

    fn move_import_selection(&mut self, amount: isize, cx: &mut Context<Reader>) {
        if self.loading {
            return;
        }
        if let Some(preview) = &mut self
            .transcript_import
            .as_mut()
            .and_then(|state| state.preview.as_mut())
        {
            let (selected, length) = match preview {
                ImportPreview::Granola { selected, rows, .. } => (selected, rows.len()),
                ImportPreview::Calendar {
                    selected, events, ..
                } => (selected, events.len()),
            };
            *selected =
                (*selected as isize + amount).clamp(0, length.saturating_sub(1) as isize) as usize;
            cx.notify();
        }
    }

    pub(super) fn choose_transcript_import_file(&mut self, cx: &mut Context<Reader>) {
        if self.loading {
            return;
        }
        let Some(root) = self.local_recordings_path() else {
            self.status = language(cx)
                .text("open-or-choose-a-local-recordings-library")
                .into();
            cx.notify();
            return;
        };
        let locale = language(cx);
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                locale
                    .text("choose-srt-webvtt-text-markdown-json-granola")
                    .into(),
            ),
        });
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = match selected.await {
                Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                    Some(path) => Some(
                        cx.background_spawn(async move { import_file(&root, &path) })
                            .await,
                    ),
                    None => None,
                },
                Ok(Ok(None)) => None,
                _ => Some(Err(io::Error::other(
                    "The system file picker could not be opened.",
                ))),
            };
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Some(Ok(PreparedImport::Transcript(path, book))) => {
                        reader.finish_transcript_import(path, *book, locale, cx)
                    }
                    Some(Ok(PreparedImport::Granola(source_name, rows))) => {
                        if let Some(import) = &mut reader.transcript_import {
                            import.preview = Some(ImportPreview::Granola {
                                source_name,
                                rows,
                                selected: 0,
                            });
                        }
                        reader.status = locale
                            .text("preview-the-export-and-import-one-meeting")
                            .into();
                    }
                    Some(Ok(PreparedImport::Calendar(source_name, events))) => {
                        if let Some(import) = &mut reader.transcript_import {
                            import.preview = Some(ImportPreview::Calendar {
                                source_name,
                                events,
                                selected: 0,
                            });
                        }
                        reader.status = locale
                            .text("preview-the-calendar-and-save-one-event")
                            .into();
                    }
                    Some(Err(error)) => {
                        reader.status = locale.message(
                            "could-not-import-this-transcript",
                            &[("error", (error).to_string())],
                        )
                    }
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_selected_granola(&mut self, cx: &mut Context<Reader>) {
        if self.loading {
            return;
        }
        let Some(root) = self.local_recordings_path() else {
            return;
        };
        let Some(ImportPreview::Granola {
            source_name,
            rows,
            selected,
        }) = self
            .transcript_import
            .as_ref()
            .and_then(|state| state.preview.as_ref())
        else {
            return;
        };
        let (source_name, row) = (source_name.clone(), rows[*selected].clone());
        let locale = language(cx);
        self.loading = true;
        self.status = locale.text("importing-selected-granola-meeting").into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { import_granola_row(&root, &source_name, &row) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok((path, book)) => reader.finish_transcript_import(path, book, locale, cx),
                    Err(error) => {
                        reader.status = locale.message(
                            "could-not-import-this-granola-row",
                            &[("error", (error).to_string())],
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_selected_calendar_event(&mut self, cx: &mut Context<Reader>) {
        if self.loading {
            return;
        }
        let Some(root) = self.local_recordings_path() else {
            return;
        };
        let Some(ImportPreview::Calendar {
            source_name,
            events,
            selected,
        }) = self
            .transcript_import
            .as_ref()
            .and_then(|state| state.preview.as_ref())
        else {
            return;
        };
        let (source_name, event) = (source_name.clone(), events[*selected].clone());
        let locale = language(cx);
        self.loading = true;
        self.status = locale.text("saving-calendar-event-context").into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { import_calendar_event(&root, &source_name, &event) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok((path, book)) => reader.finish_transcript_import(path, book, locale, cx),
                    Err(error) => {
                        reader.status = locale.message(
                            "could-not-import-this-calendar-event",
                            &[("error", (error).to_string())],
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn import_pasted_transcript(&mut self, cx: &mut Context<Reader>) {
        if self.loading {
            return;
        }
        let Some(root) = self.local_recordings_path() else {
            self.status = language(cx)
                .text("open-or-choose-a-local-recordings-library")
                .into();
            cx.notify();
            return;
        };
        let Some(editor) = &self.transcript_import else {
            return;
        };
        let text = editor.input.read(cx).value().to_owned();
        let locale = language(cx);
        self.loading = true;
        self.status = locale.text("importing-transcript").into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    import_transcript(&root, None, "pasted-transcript.txt", &text)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok((path, book)) => reader.finish_transcript_import(path, book, locale, cx),
                    Err(error) => {
                        reader.status = locale.message(
                            "could-not-import-this-transcript",
                            &[("error", (error).to_string())],
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_transcript_import(
        &mut self,
        path: PathBuf,
        book: Notebook,
        locale: crate::appearance::Language,
        cx: &mut Context<Reader>,
    ) {
        self.transcript_import = None;
        self.show(Ok(OpenedFolder::Notebook(path, Box::new(book))), cx);
        self.status = locale
            .text("transcript-imported-the-source-text-is-kept")
            .into();
    }
}

fn import_file(root: &Path, path: &Path) -> io::Result<PreparedImport> {
    let file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    if metadata.len() > 25 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "This import exceeds the 25 MB file limit.",
        ));
    }
    let mut bytes = Vec::new();
    file.take((25 * 1024 * 1024 + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 25 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "This import exceeds the 25 MB file limit.",
        ));
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("imported-transcript.txt");
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "csv" => Ok(PreparedImport::Granola(
            name.to_owned(),
            parse_granola_csv(&bytes)?,
        )),
        "ics" => Ok(PreparedImport::Calendar(
            name.to_owned(),
            parse_ics(&bytes)?,
        )),
        _ => {
            let text = String::from_utf8(bytes).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "The transcript is not valid UTF-8.",
                )
            })?;
            let (path, book) = import_transcript(root, None, name, &text)?;
            Ok(PreparedImport::Transcript(path, Box::new(book)))
        }
    }
}

fn preview_text(value: &str) -> String {
    let mut preview = value.chars().take(1_500).collect::<String>();
    if value.chars().count() > 1_500 {
        preview.push('…');
    }
    preview
}
