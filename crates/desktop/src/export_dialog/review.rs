use super::*;
use gpui::ClipboardItem;
use sonafolio_notebook::{
    Notebook, NotebookAnnotations,
    minutes::{Minutes, Selection, quote_id},
};
use uuid::Uuid;

pub(super) struct MinutesReview {
    book: Notebook,
    annotations: NotebookAnnotations,
    summary: String,
    links: Vec<(String, String, bool)>,
    selection: Selection,
    pub(super) preview: Minutes,
    previous: Option<Uuid>,
    writable: bool,
    advanced: bool,
    draft: Option<usize>,
    confirm_clipboard: bool,
    correction: Option<crate::spelling::QuickCorrection>,
    rules: Vec<sonafolio_notebook::vocabulary::Corrections>,
}

impl MinutesReview {
    fn include_links(&mut self) {
        for (name, url, selected) in &self.links {
            if *selected && !self.preview.summary.contains(url) {
                if !self.preview.summary.is_empty() {
                    self.preview.summary.push_str("\n\n")
                }
                self.preview.summary.push_str(&format!("{name} · {url}"));
            }
        }
    }

    pub(super) fn render(
        &self,
        format: ExportKind,
        shared: Option<&crate::sharing::SharedFolder>,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let l = language(cx);
        let palette = crate::appearance::colors(cx);
        let heading = |text: String| {
            div()
                .pt_3()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(text)
        };
        let mut panel = div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(l.text("choose-the-material-to-include-the-preview"));
        if !self.summary.is_empty() {
            panel = panel.child(crate::controls::checkbox(
                "minutes-summary",
                l.text("transcript-summary"),
                self.selection.summary,
                |r, cx| r.update_minutes(cx, |s| s.summary = !s.summary),
                cx,
            ));
        }
        for (i, (name, _, checked)) in self.links.iter().enumerate() {
            panel = panel.child(crate::controls::checkbox(
                ("minutes-drive", i),
                format!("Drive · {name}"),
                *checked,
                move |r, c| {
                    if let Some(link) = r
                        .export_dialog
                        .as_mut()
                        .and_then(|d| d.minutes.as_mut())
                        .and_then(|review| review.links.get_mut(i))
                    {
                        link.2 = !link.2;
                        r.update_minutes(c, |_| {});
                    }
                },
                cx,
            ));
        }
        if let Some(i) = self.draft {
            let draft = &self.annotations.drafts[i];
            panel = panel
                .child(heading(format!(
                    "{} {}",
                    l.text("private-recap-draft"),
                    i + 1
                )))
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child(l.text("minutes-draft-choice")),
                );
            let mut list = div()
                .id("review-recap-lines")
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_1()
                .max_h(gpui::px(174.))
                .overflow_y_scroll();
            for (j, line) in draft
                .text
                .lines()
                .enumerate()
                .filter(|(_, line)| !line.trim().is_empty())
            {
                let id = draft.id.clone();
                list = list.child(crate::controls::checkbox(
                    ("minutes-line", j),
                    line.trim_start_matches('#').trim().to_owned(),
                    self.selection
                        .recap
                        .as_ref()
                        .is_some_and(|(_, lines)| lines.contains(&j)),
                    move |r, c| {
                        r.update_minutes(c, |selection| {
                            let (_, lines) =
                                selection.recap.get_or_insert_with(|| (id.clone(), vec![]));
                            if lines.contains(&j) {
                                lines.retain(|n| *n != j);
                            } else {
                                lines.push(j);
                            }
                        })
                    },
                    cx,
                ));
            }
            panel = panel.child(list);
        }
        if !self.annotations.notes.is_empty() {
            panel = panel.child(crate::controls::checkbox(
                "minutes-private",
                l.text("include-my-private-notes"),
                self.selection.private_notes,
                |r, cx| r.update_minutes(cx, |s| s.private_notes = !s.private_notes),
                cx,
            ));
        }
        if self.selection.private_notes {
            panel = panel
                .child(
                    div()
                        .text_color(crate::appearance::colors(cx).warning)
                        .child(l.text("all-notes-included")),
                )
                .child(
                    div()
                        .id("private-preview")
                        .max_h(gpui::px(124.))
                        .overflow_y_scroll()
                        .child(self.preview.selected_notes.clone()),
                );
        }
        if !self.annotations.entries.is_empty() {
            panel = panel.child(heading(l.text("choose-marked-items").into()));
        }
        for (i, entry) in self.annotations.entries.iter().enumerate() {
            let id = entry.id.clone();
            panel = panel.child(crate::controls::checkbox(
                ("minutes-moment", i),
                format!("{} · {}", elapsed_stamp(entry.elapsed_ms), entry.text),
                self.selection.moments.contains(&id),
                move |r, cx| r.update_minutes(cx, |s| toggle(&mut s.moments, &id)),
                cx,
            ));
        }
        for (i, slide) in self
            .annotations
            .slides
            .iter()
            .enumerate()
            .filter(|(_, s)| s.ocr_text.as_deref().is_some_and(|t| !t.trim().is_empty()))
        {
            let id = slide.id.clone();
            panel = panel.child(crate::controls::checkbox(
                ("minutes-slide", i),
                format!(
                    "{} · {}",
                    l.text("slide-text-2"),
                    elapsed_stamp(slide.elapsed_ms)
                ),
                self.selection.slides.contains(&id),
                move |r, cx| r.update_minutes(cx, |s| toggle(&mut s.slides, &id)),
                cx,
            ));
        }
        if !self.book.transcript.is_empty() {
            let mut quotes = div()
                .id("minutes-transcript-quotes")
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_1()
                .max_h(gpui::px(180.))
                .overflow_y_scroll();
            for (i, row) in self
                .book
                .transcript
                .iter()
                .enumerate()
                .filter(|(_, row)| !row.marker && !row.text.trim().is_empty())
            {
                let id = quote_id(row);
                let excerpt: String = row.text.chars().take(100).collect();
                let excerpt = if row.text.chars().count() > 100 {
                    format!("{excerpt}…")
                } else {
                    excerpt
                };
                quotes = quotes.child(crate::controls::checkbox(
                    ("minutes-quote", i),
                    format!(
                        "{} · {} · {} · “{excerpt}”",
                        l.text("transcript-quote"),
                        elapsed_stamp(row.start_ms),
                        row.label,
                    ),
                    self.selection.transcript_quotes.contains(&id),
                    move |r, cx| {
                        r.update_minutes(cx, |selection| {
                            toggle(&mut selection.transcript_quotes, &id)
                        })
                    },
                    cx,
                ));
            }
            panel = panel
                .child(heading(l.text("include-transcript-quotes").into()))
                .child(quotes);
        }
        let preview = l.text("outgoing-preview");
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .rounded_lg()
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .child(
                    div()
                        .id("minutes-preview-title")
                        .role(Role::Heading)
                        .aria_level(2)
                        .font_family(crate::workspace::DISPLAY)
                        .text_size(gpui::px(25.))
                        .child(preview),
                )
                .child(
                    div()
                        .id("review-scope")
                        .role(Role::Status)
                        .text_sm()
                        .text_color(if self.preview.selected_notes.is_empty() {
                            palette.muted
                        } else {
                            palette.warning
                        })
                        .child(format!(
                            "{} · {} {} · {} {} · {} {}",
                            l.text(if self.preview.selected_notes.is_empty() {
                                "private-excluded"
                            } else {
                                "all-notes-included"
                            }),
                            l.text("marked-count"),
                            self.preview.items.len(),
                            l.text("quotes-count"),
                            self.preview.transcript_quotes.len(),
                            l.text("lines-count"),
                            self.preview
                                .recap
                                .as_ref()
                                .map_or(0, |r| r.text.lines().count())
                        )),
                )
                .when(!self.preview.summary.is_empty(), |s| {
                    s.child(div().text_sm().child(l.text("transcript-summary")))
                })
                .child(div().child(self.preview.text(l.is_french()))),
        );
        if self.preview.has_content() {
            if let Some(form) = &self.correction {
                panel = panel
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette.muted)
                            .child(l.text("quick-minutes")),
                    )
                    .child(form.render(
                        Reader::correct_minutes,
                        |r, c| r.toggle_minutes_correction(false, c),
                        cx,
                    ));
            } else if self.writable {
                panel = panel.child(button(
                    "minutes-correct",
                    l.text("quick-correct").into(),
                    |r, c| r.toggle_minutes_correction(true, c),
                    cx,
                ));
            }
            if self.confirm_clipboard {
                panel = panel
                    .child(
                        div()
                            .id("email-clipboard-warning")
                            .role(Role::Status)
                            .text_color(palette.warning)
                            .child(l.text("clipboard-warning")),
                    )
                    .child(button(
                        "cancel-email",
                        l.text("cancel").into(),
                        |r, c| {
                            if let Some(review) =
                                r.export_dialog.as_mut().and_then(|d| d.minutes.as_mut())
                            {
                                review.confirm_clipboard = false;
                                c.notify();
                            }
                        },
                        cx,
                    ));
            }
            let mut formats = div().flex().flex_wrap().gap_2();
            for (i, kind) in [
                ExportKind::Word,
                ExportKind::Pdf,
                ExportKind::Markdown,
                ExportKind::Text,
                ExportKind::Html,
            ]
            .into_iter()
            .enumerate()
            {
                formats = formats.child(option_button(
                    ("minutes-kind", i),
                    kind.extension().to_uppercase(),
                    kind == format,
                    move |r, cx| r.set_export_options(cx, |o| o.kind = kind),
                    cx,
                ));
            }
            panel = panel.when(self.advanced, |s| s.child(formats)).child(
                crate::controls::action_row()
                    .child(crate::workspace::primary(
                        "minutes-copy",
                        l.text("copy-for-email-or-google-docs").into(),
                        |r, cx| r.copy_reviewed_minutes(false, cx),
                        cx,
                    ))
                    .child(button(
                        "minutes-doc",
                        l.text("drive-create").into(),
                        Reader::minutes_doc,
                        cx,
                    ))
                    .child(button(
                        "minutes-email",
                        l.text(if self.confirm_clipboard {
                            "copy-open-email"
                        } else {
                            "draft-minutes-email"
                        })
                        .into(),
                        Reader::draft_reviewed_minutes_email,
                        cx,
                    ))
                    .child(button(
                        "copy-markdown-minutes",
                        l.text("minutes-markdown").into(),
                        |r, c| r.copy_reviewed_markdown(c),
                        cx,
                    ))
                    .when(self.advanced, |s| {
                        s.child(button(
                            "minutes-ai",
                            l.text("copy-context-for-ai").into(),
                            |r, cx| r.copy_reviewed_minutes(true, cx),
                            cx,
                        ))
                    })
                    .child(button(
                        "minutes-export",
                        l.text("save-document").into(),
                        Reader::save_export,
                        cx,
                    )),
            );
            if self.advanced
                && let Some(folder) = shared
            {
                panel = panel.child(
                    crate::controls::action_row()
                        .child(button(
                            "minutes-save-to-shared",
                            l.text("save-html-to-shared-folder").into(),
                            Reader::save_reviewed_minutes_to_shared,
                            cx,
                        ))
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.muted)
                                .child(folder.path().display().to_string()),
                        ),
                );
            }
            if self.advanced && self.writable && self.previous != Some(self.preview.revision) {
                panel = panel.child(button(
                    "minutes-approve",
                    l.text("approve-this-copy-for-authorized-mcp-clients")
                        .into(),
                    |r, cx| r.publish_minutes(false, cx),
                    cx,
                ));
            }
        } else {
            panel = panel.child(l.text("select-a-source-or-add-a-decision"));
        }
        if self.advanced && self.writable && self.previous.is_some() {
            panel = panel.child(button(
                "minutes-withdraw",
                l.text("withdraw-approved-copy").into(),
                |r, cx| r.publish_minutes(true, cx),
                cx,
            ));
        }
        panel = panel
            .child(button(
                "minutes-options",
                if self.advanced {
                    l.text("hide-advanced-sharing")
                } else {
                    l.text("advanced-sharing")
                }
                .into(),
                |r, c| {
                    if let Some(review) = r.export_dialog.as_mut().and_then(|d| d.minutes.as_mut())
                    {
                        review.advanced = !review.advanced;
                    }
                    c.notify();
                },
                cx,
            ))
            .when(self.advanced, |s| {
                s.child(button(
                    "minutes-all-exports",
                    l.text("export-formats-notebook-backup").into(),
                    Reader::show_export,
                    cx,
                ))
                .when(
                    self.writable && crate::agenda::DIRECT_DRIVE_AVAILABLE,
                    |s| {
                        s.child(button(
                            "minutes-drive-backup",
                            l.text("back-up-notebook-to-google-drive").into(),
                            Reader::drive_export,
                            cx,
                        ))
                    },
                )
            });
        panel.child(crate::back_button(
            "minutes-back",
            l.text("back").into(),
            Reader::close_export,
            cx,
        ))
    }
}

// Quotes and their speaker labels are validated against the source transcript.
fn correct_preview(
    minutes: &mut Minutes,
    rule: &sonafolio_notebook::vocabulary::Corrections,
) -> bool {
    let mut changed = false;
    let mut replace = |value: &mut String| {
        let next = rule.apply(value);
        if next != *value {
            *value = next.into_owned();
            changed = true;
        }
    };
    replace(&mut minutes.title);
    replace(&mut minutes.summary);
    replace(&mut minutes.selected_notes);
    if let Some(recap) = &mut minutes.recap {
        replace(&mut recap.text);
    }
    for item in &mut minutes.items {
        replace(&mut item.text);
        if let Some(owner) = &mut item.owner {
            replace(owner);
        }
    }
    if changed {
        minutes.revision = Uuid::new_v4();
    }
    changed
}

fn toggle(ids: &mut Vec<String>, id: &str) {
    if ids.iter().any(|old| old == id) {
        ids.retain(|old| old != id);
    } else {
        ids.push(id.to_owned());
    }
}

enum DraftEmail {
    Open(String),
    ConfirmClipboard,
    CopyAndOpen(String),
}

fn draft_email(title: &str, text: &str, confirmed: bool) -> DraftEmail {
    let subject: String = title
        .chars()
        .take(200)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let base = format!("mailto:?subject={}", mailto_value(&subject));
    let url = format!("{base}&body={}", mailto_value(text));
    if url.len() <= 8192 {
        DraftEmail::Open(url)
    } else if confirmed {
        DraftEmail::CopyAndOpen(base)
    } else {
        DraftEmail::ConfirmClipboard
    }
}

fn mailto_value(value: &str) -> String {
    use std::fmt::Write;
    let mut field = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            field.push(char::from(byte));
        } else {
            let _ = write!(field, "%{byte:02X}");
        }
    }
    field
}

impl Reader {
    fn save_reviewed_minutes_to_shared(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let (Some(folder), Some(book), Some(dialog)) = (
            self.shared_folder.clone(),
            self.notebook.as_ref(),
            self.export_dialog.as_mut(),
        ) else {
            return;
        };
        let Some(minutes) = dialog
            .minutes
            .as_ref()
            .map(|review| review.preview.clone())
            .filter(|minutes| minutes.has_content() && minutes.matches_transcript(book))
        else {
            return;
        };
        let Some(session) = self.local_path.clone().or_else(|| {
            self.snapshot
                .as_ref()
                .map(|directory| directory.path().join("notebook"))
        }) else {
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        dialog.cancelled = Some(Arc::clone(&cancelled));
        let locale = language(cx);
        let paper = dialog.options.paper;
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    if !minutes.matches_transcript(&Notebook::open_transcript(&session)?) {
                        return Err(io::Error::other(locale.text("minutes-outdated")));
                    }
                    let library = folder.open()?;
                    let path = library.reviewed_minutes_destination(minutes.revision)?;
                    sonafolio_notebook::exports::export_minutes(
                        &session,
                        &minutes,
                        &path,
                        ExportKind::Html,
                        paper,
                        locale.is_french(),
                        &cancelled,
                    )?;
                    Ok::<_, io::Error>(path)
                })
                .await;
            let _ = reader.update(cx, |r, cx| {
                r.loading = false;
                if let Some(dialog) = &mut r.export_dialog {
                    dialog.cancelled = None;
                }
                r.status = match result {
                    Ok(path) => language(cx).message(
                        "reviewed-minutes-saved-to-shared-folder",
                        &[("path", path.display().to_string())],
                    ),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        locale.text("export-cancelled").into()
                    }
                    Err(error) => format!("{} {error}", locale.text("could-not-export")),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn review_minutes(&mut self, cx: &mut Context<Self>) {
        let Some(book) = self.notebook.as_ref() else {
            return;
        };
        let path = self
            .local_path
            .clone()
            .or_else(|| self.snapshot.as_ref().map(|s| s.path().join("notebook")));
        let Some(path) = path else { return };
        let links = sonafolio_notebook::vocabulary::session_library(&path)
            .and_then(|root| {
                self.drive
                    .links
                    .get(&crate::drive::key(root, "session", &book.id))
            })
            .into_iter()
            .flatten()
            .filter_map(|d| Some((d.name.clone(), d.url()?, false)))
            .collect();
        if let Some(dialog) = &mut self.export_dialog {
            dialog.loading_minutes = true;
        }
        let id = book.id.clone();
        let version = book.active_version.clone();
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let annotations = Notebook::read_annotations(&path)?;
                    let previous = Minutes::read(&path)?.map(|m| m.revision);
                    let summary = crate::workspace::overview::current_summary(&path, &version)?;
                    Ok::<_, io::Error>((annotations, previous, summary, version))
                })
                .await;
            _ = reader.update(cx, |r, cx| {
                r.loading = false;
                let Some(dialog) = r.export_dialog.as_mut() else {
                    cx.notify();
                    return;
                };
                dialog.loading_minutes = false;
                match result {
                    Ok((annotations, previous, summary, version)) => {
                        if let Some(book) = r
                            .notebook
                            .as_ref()
                            .filter(|b| b.id == id && b.active_version == version)
                        {
                            let selection = Selection {
                                summary: !summary.is_empty(),
                                ..Selection::default()
                            };
                            let preview =
                                Minutes::prepare(book, &annotations, &summary, &selection);
                            let draft = crate::notebook_extras::DraftSelection::resolve(
                                r.recap_selection.as_ref(),
                                book,
                                &annotations.drafts,
                            )
                            .filter(|&i| {
                                !annotations.drafts[i].id.is_empty()
                                    && annotations
                                        .drafts
                                        .iter()
                                        .filter(|d| {
                                            d.id == annotations.drafts[i].id
                                                && d.version_id == version
                                        })
                                        .count()
                                        == 1
                            });
                            dialog.minutes = Some(MinutesReview {
                                links,
                                draft,
                                confirm_clipboard: false,
                                correction: None,
                                rules: Vec::new(),
                                book: book.clone(),
                                advanced: false,
                                annotations,
                                previous,
                                summary,
                                selection,
                                preview,
                                writable: r.local_path.is_some(),
                            });
                            dialog.excerpt = None;
                            if dialog.options.kind == ExportKind::SessionArchive {
                                dialog.options.kind = ExportKind::Word;
                            }
                        }
                    }
                    Err(error) => r.status = error.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_minutes_correction(&mut self, open: bool, cx: &mut Context<Self>) {
        if let Some(review) = self.export_dialog.as_mut().and_then(|d| d.minutes.as_mut()) {
            review.correction = open.then(|| crate::spelling::QuickCorrection::new(cx));
            cx.notify();
        }
    }

    fn correct_minutes(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(review) = self.export_dialog.as_mut().and_then(|d| d.minutes.as_mut()) else {
            return;
        };
        let Some(form) = &review.correction else {
            return;
        };
        if !review.writable {
            return;
        }
        let l = language(cx);
        let (request, rule) = match form.rule(cx) {
            Ok(pair) => pair,
            Err(message) => {
                self.status = message;
                cx.notify();
                return;
            }
        };
        let mut next = review.preview.clone();
        if !correct_preview(&mut next, &rule) {
            self.status = l.text("quick-no-match").into();
            cx.notify();
            return;
        }
        match crate::spelling::remember_request(&request, l) {
            Ok(message) => {
                review.preview = next;
                review.confirm_clipboard = false;
                review.rules.push(rule);
                review.correction = None;
                self.status = message;
                self.refresh_vocabulary_projection(cx);
            }
            Err(error) => self.status = l.message("quick-error", &[("error", error.to_string())]),
        }
        cx.notify();
    }

    pub(crate) fn refresh_minutes_projection(&mut self, book: &Notebook) {
        if let Some(review) = self.export_dialog.as_mut().and_then(|d| d.minutes.as_mut())
            && !review.rules.is_empty()
            && review.book.id == book.id
            && review.book.active_version == book.active_version
        {
            review.book = book.clone();
            review.preview = Minutes::prepare(
                book,
                &review.annotations,
                &review.summary,
                &review.selection,
            );
            for rule in &review.rules {
                correct_preview(&mut review.preview, rule);
            }
            review.include_links();
            review.confirm_clipboard = false;
        }
    }

    fn update_minutes(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Selection)) {
        if let Some(review) = self.export_dialog.as_mut().and_then(|d| d.minutes.as_mut()) {
            review.confirm_clipboard = false;
            change(&mut review.selection);
            review.preview.select(
                &review.book,
                &review.annotations,
                &review.summary,
                &review.selection,
            );
            review.preview.title = review.book.title.clone();
            for rule in &review.rules {
                correct_preview(&mut review.preview, rule);
            }
            review.include_links();
            self.status.clear();
            cx.notify();
        }
    }

    fn copy_reviewed_markdown(&mut self, cx: &mut Context<Self>) {
        let Some(review) = self.export_dialog.as_ref().and_then(|d| d.minutes.as_ref()) else {
            return;
        };
        let l = language(cx);
        if self.minutes_current(&review.preview) {
            cx.write_to_clipboard(ClipboardItem::new_string(format!(
                "# {}\n",
                review.preview.text(l.is_french())
            )));
            self.status = l.text("preview-copied").into();
        } else {
            self.status = l.text("minutes-outdated").into();
        }
        cx.notify();
    }

    fn copy_reviewed_minutes(&mut self, plain: bool, cx: &mut Context<Self>) {
        let Some(review) = self.export_dialog.as_ref().and_then(|d| d.minutes.as_ref()) else {
            return;
        };
        let l = language(cx);
        if !self.minutes_current(&review.preview) {
            self.status = l.text("minutes-outdated").into();
            cx.notify();
            return;
        }
        let text = review.preview.text(l.is_french());
        #[cfg(any(windows, target_os = "macos"))]
        if !plain {
            let html = format!(
                "<article>{}</article>",
                text.split("\n\n")
                    .map(|p| format!(
                        "<p>{}</p>",
                        p.replace('&', "&amp;")
                            .replace('<', "&lt;")
                            .replace('>', "&gt;")
                            .replace('\n', "<br>")
                    ))
                    .collect::<String>()
            );
            if arboard::Clipboard::new()
                .and_then(|mut clip| clip.set_html(html.as_str(), Some(text.as_str())))
                .is_ok()
            {
                self.status = l.text("formatted-minutes-copied").into();
                cx.notify();
                return;
            }
        }
        let _ = plain;
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status = l.text("preview-copied").into();
        cx.notify();
    }

    fn minutes_current(&self, minutes: &Minutes) -> bool {
        self.notebook
            .as_ref()
            .is_some_and(|book| minutes.matches_transcript(book))
            && self.local_path.as_ref().is_none_or(|path| {
                Notebook::open_transcript(path).is_ok_and(|book| minutes.matches_transcript(&book))
            })
    }

    fn minutes_doc(&mut self, cx: &mut Context<Self>) {
        let Some(review) = self.export_dialog.as_ref().and_then(|d| d.minutes.as_ref()) else {
            return;
        };
        if !review.preview.has_content() {
            return;
        }
        let locale = language(cx);
        if !self.minutes_current(&review.preview) {
            self.status = locale.text("minutes-outdated").into();
            cx.notify();
            return;
        }
        let text = review.preview.text(locale.is_french());
        self.create_doc(review.preview.title.clone(), text, cx);
    }

    fn draft_reviewed_minutes_email(&mut self, cx: &mut Context<Self>) {
        let Some(review) = self.export_dialog.as_ref().and_then(|d| d.minutes.as_ref()) else {
            return;
        };
        if !review.preview.has_content() {
            return;
        }
        let locale = language(cx);
        if !self.minutes_current(&review.preview) {
            self.status = locale.text("minutes-outdated").into();
            cx.notify();
            return;
        }
        let text = review.preview.text(locale.is_french());
        match draft_email(&review.preview.title, &text, review.confirm_clipboard) {
            DraftEmail::Open(url) => cx.open_url(&url),
            DraftEmail::ConfirmClipboard => {
                if let Some(review) = self.export_dialog.as_mut().and_then(|d| d.minutes.as_mut()) {
                    review.confirm_clipboard = true;
                    cx.notify();
                }
            }
            DraftEmail::CopyAndOpen(base) => {
                if let Some(review) = self.export_dialog.as_mut().and_then(|d| d.minutes.as_mut()) {
                    review.confirm_clipboard = false;
                }
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                cx.open_url(&base);
                self.status = locale.text("minutes-copied-for-long-email").into();
                cx.notify();
            }
        }
    }

    fn publish_minutes(&mut self, withdraw: bool, cx: &mut Context<Self>) {
        let Some(path) = self.local_path.clone() else {
            return;
        };
        let Some(review) = self.export_dialog.as_ref().and_then(|d| d.minutes.as_ref()) else {
            return;
        };
        if self.loading {
            return;
        }
        let prev = review.previous;
        let next = (!withdraw).then(|| review.preview.clone());
        self.loading = true;
        cx.notify();
        let session_id = review.preview.session_id.clone();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    Minutes::replace(&path, prev, next.as_ref())?;
                    Ok::<_, io::Error>(next.map(|m| m.revision))
                })
                .await;
            _ = reader.update(cx, |r, cx| {
                r.loading = false;
                if let Some(review) = r.export_dialog.as_mut().and_then(|d| d.minutes.as_mut())
                    && review.preview.session_id == session_id
                {
                    match result {
                        Ok(revision) => {
                            review.previous = revision;
                            r.status = if withdraw {
                                language(cx).text("approved-copy-withdrawn")
                            } else {
                                language(cx).text("approved-copy-saved-client-permissions-apply")
                            }
                            .into();
                        }
                        Err(error) => r.status = error.to_string(),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spelling_changes_the_outgoing_copy_and_preserves_quote_provenance() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path();
        std::fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-01-01T10:00:00Z"}"#,
        )
        .unwrap();
        std::fs::write(path.join("transcript.jsonl"),r#"{"seq":1,"kind":"segment","source":"Local","startMs":5,"endMs":20,"text":"Polariss"}"#).unwrap();
        let book = Notebook::open(path).unwrap();
        let selection = Selection {
            summary: true,
            transcript_quotes: vec![quote_id(&book.transcript[0])],
            ..Default::default()
        };
        let mut minutes = Minutes::prepare(
            &book,
            &NotebookAnnotations::default(),
            "Polariss update",
            &selection,
        );
        let old = minutes.revision;
        let mut vocabulary = sonafolio_notebook::matters::MatterVocabulary::default();
        vocabulary
            .corrections
            .insert("Polariss".into(), "Polaris".into());
        let rule = sonafolio_notebook::vocabulary::Corrections::with_global(Some(&vocabulary), &[]);
        assert!(correct_preview(&mut minutes, &rule));
        assert_ne!(minutes.revision, old);
        assert_eq!(minutes.summary, "Polaris update");
        assert_eq!(minutes.transcript_quotes[0].text, "Polariss");
        assert!(minutes.matches_transcript(&book));
        assert!(!correct_preview(&mut minutes, &rule));
    }

    #[test]
    fn long_email_requires_explicit_clipboard_choice() {
        let body = "é".repeat(1500);
        assert!(matches!(
            draft_email("Test", &body, false),
            DraftEmail::ConfirmClipboard
        ));
        assert!(
            matches!(draft_email("Test",&body,true),DraftEmail::CopyAndOpen(url) if url=="mailto:?subject=Test")
        );
        assert!(
            matches!(draft_email("Test","Friday",false),DraftEmail::Open(url) if url.ends_with("&body=Friday"))
        );
    }

    #[test]
    fn encodes_draft_content_as_a_single_mailto_value() {
        assert_eq!(
            mailto_value(
                "Décision &bcc=
%20"
            ),
            "D%C3%A9cision%20%26bcc%3D%0A%2520"
        );
    }
}
