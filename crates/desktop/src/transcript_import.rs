use super::{OpenedFolder, Reader, button};
use crate::{
    appearance::{colors, language},
    text_entry::multiline::MultilineTextInput,
};
use gpui::{AnyElement, Context, Entity, PathPromptOptions, Role, div, prelude::*, px};
use sha2::{Digest, Sha256};
use sonafolio_notebook::{
    Notebook,
    calendar_import::{CalendarEvent, import_calendar_event, parse_ics},
    granola_import::{GranolaRow, import_granola_row, parse_granola_csv},
    transcript_import::import_transcript,
};
use std::{
    collections::HashMap,
    io::{self, Read},
    path::{Path, PathBuf},
};

pub(super) struct TranscriptImport {
    input: Entity<MultilineTextInput>,
    preview: Option<ImportPreview>,
}

enum ImportPreview {
    Batch(Vec<BatchFileResult>),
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
    Batch(Vec<BatchFileResult>),
    Granola(String, Vec<GranolaRow>),
    Calendar(String, Vec<CalendarEvent>),
}

struct BatchFileResult {
    source_name: String,
    outcome: BatchFileOutcome,
}

enum BatchFileOutcome {
    Imported(String),
    Duplicate(String),
    Specialized,
    Failed(String),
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
                    .map(crate::typography::group)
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
                        locale.text("choose-transcript-files").into(),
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
                    .map(crate::typography::group)
                    .child(if matches!(preview, ImportPreview::Batch(_)) {
                        locale.text("transcript-import-batch-completed")
                    } else {
                        locale.text("choose-one-meeting")
                    }),
            );
        match preview {
            ImportPreview::Batch(results) => {
                let imported = results
                    .iter()
                    .filter(|result| matches!(&result.outcome, BatchFileOutcome::Imported(_)))
                    .count();
                panel = panel
                    .child(div().flex().flex_col().gap_1().children(
                        results.iter().enumerate().map(|(index, result)| {
                            let outcome = match &result.outcome {
                                BatchFileOutcome::Imported(title) => locale.message(
                                    "transcript-import-batch-imported",
                                    &[("value1", title.clone())],
                                ),
                                BatchFileOutcome::Duplicate(first_name) => locale.message(
                                    "transcript-import-batch-duplicate",
                                    &[("value1", first_name.clone())],
                                ),
                                BatchFileOutcome::Specialized => locale
                                    .text("transcript-import-batch-special-file")
                                    .to_owned(),
                                BatchFileOutcome::Failed(error) => locale.message(
                                    "transcript-import-batch-failed",
                                    &[("value1", error.clone())],
                                ),
                            };
                            div()
                                .id(format!("transcript-import-result-{index}"))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .p_2()
                                .rounded_md()
                                .bg(colors(cx).surface)
                                .child(div().child(result.source_name.clone()))
                                .child(div().text_sm().child(outcome))
                        }),
                    ))
                    .child(locale.message(
                        "transcript-import-batch-summary",
                        &[
                            ("value1", imported.to_string()),
                            ("value2", results.len().to_string()),
                        ],
                    ))
                    .child(button(
                        "transcript-import-close-batch",
                        locale.text("cancel").into(),
                        Reader::cancel_transcript_import,
                        cx,
                    ));
            }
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
                    .child(div().map(crate::typography::group).child(row.title.clone()))
                    .when(!row.date.is_empty(), |panel| panel.child(row.date.clone()))
                    .when(!row.participants.is_empty(), |panel| {
                        panel.child(locale.message(
                            "granola-participants",
                            &[("names", row.participants.clone())],
                        ))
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
                    .child(
                        div()
                            .map(crate::typography::group)
                            .child(event.title.clone()),
                    )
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
                ImportPreview::Batch(_) => return,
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
            multiple: true,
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
                Ok(Ok(Some(paths))) if paths.len() > 1 => Some(Ok(cx
                    .background_spawn(async move { import_files(&root, &paths) })
                    .await)),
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
                    Some(Ok(PreparedImport::Batch(results))) => {
                        if let Some(import) = &mut reader.transcript_import {
                            import.preview = Some(ImportPreview::Batch(results));
                        }
                        reader.status = locale.text("transcript-import-batch-completed").into();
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
    let bytes = read_import_file(path)?;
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

fn import_files(root: &Path, paths: &[PathBuf]) -> PreparedImport {
    let mut seen = HashMap::<[u8; 32], String>::new();
    let results = paths
        .iter()
        .map(|path| {
            let source_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("imported-transcript.txt")
                .to_owned();
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if matches!(extension.as_str(), "csv" | "ics") {
                return BatchFileResult {
                    source_name,
                    outcome: BatchFileOutcome::Specialized,
                };
            }
            let bytes = match read_import_file(path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    return BatchFileResult {
                        source_name,
                        outcome: BatchFileOutcome::Failed(error.to_string()),
                    };
                }
            };
            if let Some(first_name) = duplicate_source(&mut seen, &bytes, &source_name) {
                return BatchFileResult {
                    source_name,
                    outcome: BatchFileOutcome::Duplicate(first_name),
                };
            }
            let text = match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(_) => {
                    return BatchFileResult {
                        source_name,
                        outcome: BatchFileOutcome::Failed(
                            "The transcript is not valid UTF-8.".to_owned(),
                        ),
                    };
                }
            };
            match import_transcript(root, None, &source_name, &text) {
                Ok((_, book)) => BatchFileResult {
                    source_name,
                    outcome: BatchFileOutcome::Imported(book.title),
                },
                Err(error) => BatchFileResult {
                    source_name,
                    outcome: BatchFileOutcome::Failed(error.to_string()),
                },
            }
        })
        .collect();
    PreparedImport::Batch(results)
}

fn read_import_file(path: &Path) -> io::Result<Vec<u8>> {
    const MAX_IMPORT_BYTES: u64 = 25 * 1024 * 1024;
    let file = std::fs::File::open(path)?;
    if file.metadata()?.len() > MAX_IMPORT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "This import exceeds the 25 MB file limit.",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_IMPORT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "This import exceeds the 25 MB file limit.",
        ));
    }
    Ok(bytes)
}

fn duplicate_source(
    seen: &mut HashMap<[u8; 32], String>,
    bytes: &[u8],
    source_name: &str,
) -> Option<String> {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    if let Some(first_name) = seen.get(&digest) {
        return Some(first_name.clone());
    }
    seen.insert(digest, source_name.to_owned());
    None
}

fn preview_text(value: &str) -> String {
    let mut preview = value.chars().take(1_500).collect::<String>();
    if value.chars().count() > 1_500 {
        preview.push('…');
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::{BatchFileOutcome, PreparedImport, import_files};
    use std::fs;

    #[test]
    fn multi_file_import_reports_import_duplicate_failure_and_specialized_files() {
        let temporary = tempfile::tempdir().unwrap();
        let library = temporary.path().join("library");
        let inputs = temporary.path().join("inputs");
        fs::create_dir(&inputs).unwrap();
        let transcript = b"A plain transcript line.";
        let first = inputs.join("first.srt");
        let duplicate = inputs.join("copy.vtt");
        let invalid = inputs.join("empty.txt");
        let granola = inputs.join("notes.csv");
        fs::write(&first, transcript).unwrap();
        fs::write(&duplicate, transcript).unwrap();
        fs::write(&invalid, "").unwrap();
        fs::write(&granola, "title,transcript").unwrap();

        let paths = vec![first, duplicate, invalid, granola];
        let PreparedImport::Batch(results) = import_files(&library, &paths) else {
            panic!("multiple files should return individual results");
        };
        assert!(matches!(&results[0].outcome, BatchFileOutcome::Imported(_)));
        assert!(matches!(
            &results[1].outcome,
            BatchFileOutcome::Duplicate(first_name) if first_name == "first.srt"
        ));
        assert!(matches!(&results[2].outcome, BatchFileOutcome::Failed(_)));
        assert!(matches!(&results[3].outcome, BatchFileOutcome::Specialized));
        assert_eq!(results.len(), paths.len());
        assert!(library.join("sessions").is_dir());
    }
}
