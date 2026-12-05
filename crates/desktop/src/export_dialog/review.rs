use super::*;
use gpui::ClipboardItem;
use sonafolio_notebook::{
    NotebookAnnotations,
    minutes::{Minutes, Selection},
};
use uuid::Uuid;

pub(super) struct MinutesReview {
    annotations: NotebookAnnotations,
    summary: String,
    selection: Selection,
    pub(super) preview: Minutes,
    previous: Option<Uuid>,
    writable: bool,
    advanced: bool,
}

impl MinutesReview {
    pub(super) fn render(&self, format: ExportKind, cx: &mut Context<Reader>) -> impl IntoElement {
        let l = language(cx);
        let mut panel = div().flex().flex_col().gap_2().child(l.pick(
            "Choose the material to include. The preview below is the outgoing text.",
            "Sélectionnez le contenu à inclure. L’aperçu ci-dessous présente le texte à partager.",
        ));
        if !self.summary.is_empty() {
            panel = panel.child(crate::controls::checkbox(
                "minutes-summary",
                l.pick("Transcript summary", "Résumé de la transcription"),
                self.selection.summary,
                |r, cx| r.update_minutes(cx, |s| s.summary = !s.summary),
                cx,
            ));
        }
        if !self.annotations.notes.is_empty() {
            panel = panel.child(crate::controls::checkbox(
                "minutes-private",
                l.pick("Include my private notes", "Inclure mes notes privées"),
                self.selection.private_notes,
                |r, cx| r.update_minutes(cx, |s| s.private_notes = !s.private_notes),
                cx,
            ));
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
                    l.pick("Slide text", "Texte de la diapositive"),
                    elapsed_stamp(slide.elapsed_ms)
                ),
                self.selection.slides.contains(&id),
                move |r, cx| r.update_minutes(cx, |s| toggle(&mut s.slides, &id)),
                cx,
            ));
        }
        let palette = crate::appearance::colors(cx);
        let preview = l.pick("Outgoing preview", "Aperçu du partage");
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
                .child(div().child(self.preview.text(l.pick(false, true)))),
        );
        if self.preview.has_content() {
            let mut formats = div().flex().flex_wrap().gap_2();
            for (i, kind) in [
                ExportKind::Word,
                ExportKind::Pdf,
                ExportKind::Markdown,
                ExportKind::Text,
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
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(crate::workspace::primary(
                        "minutes-copy",
                        l.pick(
                            "Copy for email or Google Docs",
                            "Copier pour courriel ou Google Docs",
                        )
                        .into(),
                        |r, cx| r.copy_reviewed_minutes(false, cx),
                        cx,
                    ))
                    .when(self.advanced, |s| {
                        s.child(button(
                            "minutes-ai",
                            l.pick("Copy context for AI", "Copier le contexte pour une IA")
                                .into(),
                            |r, cx| r.copy_reviewed_minutes(true, cx),
                            cx,
                        ))
                    })
                    .child(button(
                        "minutes-export",
                        l.pick("Save document…", "Enregistrer le document…").into(),
                        Reader::save_export,
                        cx,
                    )),
            );
            if self.advanced && self.writable && self.previous != Some(self.preview.revision) {
                panel = panel.child(button(
                    "minutes-approve",
                    l.pick(
                        "Approve this copy for authorized MCP clients",
                        "Approuver cette copie pour les clients MCP autorisés",
                    )
                    .into(),
                    |r, cx| r.publish_minutes(false, cx),
                    cx,
                ));
            }
        } else {
            panel = panel.child(l.pick(
                "Select a source, or add a decision or generate a meeting summary first.",
                "Sélectionnez une source, ajoutez une décision ou générez un résumé de la réunion.",
            ));
        }
        if self.advanced && self.writable && self.previous.is_some() {
            panel = panel.child(button(
                "minutes-withdraw",
                l.pick("Withdraw approved copy", "Retirer la copie approuvée")
                    .into(),
                |r, cx| r.publish_minutes(true, cx),
                cx,
            ));
        }
        panel = panel
            .child(button(
                "minutes-options",
                if self.advanced {
                    l.pick("Hide advanced sharing", "Masquer le partage avancé")
                } else {
                    l.pick("Advanced sharing…", "Partage avancé…")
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
                    l.pick(
                        "Export formats & notebook backup",
                        "Formats d’export et sauvegarde du carnet",
                    )
                    .into(),
                    Reader::show_export,
                    cx,
                ))
                .when(
                    self.writable && crate::agenda::DIRECT_DRIVE_AVAILABLE,
                    |s| {
                        s.child(button(
                            "minutes-drive-backup",
                            l.pick(
                                "Back up notebook to Google Drive…",
                                "Sauvegarder le carnet sur Google Drive…",
                            )
                            .into(),
                            Reader::drive_export,
                            cx,
                        ))
                    },
                )
            });
        panel.child(button(
            "minutes-back",
            l.pick("Back", "Retour").into(),
            Reader::close_export,
            cx,
        ))
    }
}

fn toggle(ids: &mut Vec<String>, id: &str) {
    if ids.iter().any(|old| old == id) {
        ids.retain(|old| old != id);
    } else {
        ids.push(id.to_owned());
    }
}

impl Reader {
    pub(crate) fn review_minutes(&mut self, cx: &mut Context<Self>) {
        let Some(book) = self.notebook.as_ref() else {
            return;
        };
        let path = self
            .local_path
            .clone()
            .or_else(|| self.snapshot.as_ref().map(|s| s.path().join("notebook")));
        let Some(path) = path else { return };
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
                            dialog.minutes = Some(MinutesReview {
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

    fn update_minutes(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Selection)) {
        if let Some(review) = self.export_dialog.as_mut().and_then(|d| d.minutes.as_mut()) {
            change(&mut review.selection);
            review
                .preview
                .select(&review.annotations, &review.summary, &review.selection);
            self.status.clear();
            cx.notify();
        }
    }

    fn copy_reviewed_minutes(&mut self, plain: bool, cx: &mut Context<Self>) {
        let Some(review) = self.export_dialog.as_ref().and_then(|d| d.minutes.as_ref()) else {
            return;
        };
        let l = language(cx);
        let text = review.preview.text(l.pick(false, true));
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
                self.status = l
                    .pick(
                        "Formatted minutes copied.",
                        "Compte rendu mis en forme copié.",
                    )
                    .into();
                cx.notify();
                return;
            }
        }
        let _ = plain;
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status = l.pick("Preview copied.", "Aperçu copié.").into();
        cx.notify();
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
            let result = cx.background_spawn(async move {
                Minutes::replace(&path, prev, next.as_ref())?;
                Ok::<_, io::Error>(next.map(|m| m.revision))
            }).await;
            _ = reader.update(cx, |r, cx| {
                r.loading = false;
                if let Some(review) = r.export_dialog.as_mut().and_then(|d| d.minutes.as_mut())
                    && review.preview.session_id == session_id {
                    match result {
                        Ok(revision) => {
                            review.previous = revision;
                            r.status = if withdraw { language(cx).pick("Approved copy withdrawn.", "Copie approuvée retirée.") }
                                else { language(cx).pick("Approved copy saved. Client permissions apply.", "Copie approuvée enregistrée. Les autorisations des clients s’appliquent.") }.into();
                        }
                        Err(error) => r.status = error.to_string(),
                    }
                }
                cx.notify();
            });
        }).detach();
    }
}
