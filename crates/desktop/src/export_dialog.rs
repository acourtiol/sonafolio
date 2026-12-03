use super::{Reader, button, text_entry::TextEntry};
mod review;
use crate::appearance::{colors, language};
use chrono::{DateTime, FixedOffset};
use gpui::{Context, Entity, Role, div, prelude::*};
use localscribe_notebook::Notebook;
use localscribe_notebook::exports::{
    ExcerptRange, ExportKind, ExportOptions, NotebookShareOptions, PaperSize, TimestampStyle,
    elapsed_stamp, export_session, parse_elapsed, share_notebook,
};
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) struct ExportDialog {
    loading_minutes: bool,
    minutes: Option<review::MinutesReview>,
    options: ExportOptions,
    excerpt: Option<(Entity<TextEntry>, Entity<TextEntry>)>,
    notebook_share: Option<NotebookShare>,
    cancelled: Option<Arc<AtomicBool>>,
}

struct NotebookShare {
    options: NotebookShareOptions,
    images: bool,
    slide_text: bool,
}

impl ExportDialog {
    pub fn running(&self) -> bool {
        self.cancelled.is_some()
    }

    pub fn render(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let title = if self.minutes.is_some() || self.loading_minutes {
            locale.pick("Review meeting minutes", "Relire le compte rendu")
        } else if self.notebook_share.is_some() {
            locale.pick("Share notebook", "Partager le carnet")
        } else {
            locale.pick("Export transcript", "Exporter la transcription")
        };
        let mut panel = div()
            .id("export-panel")
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("export-title")
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(title)
                    .text_2xl()
                    .child(title),
            );
        if self.loading_minutes {
            return panel.child(locale.pick("Preparing your preview…", "Préparation de l’aperçu…"));
        }
        if self.running() {
            return panel
                .child(
                    div().id("export-progress").role(Role::Status).child(
                        locale.pick("Preparing the export…", "Préparation de l’exportation…"),
                    ),
                )
                .child(button(
                    "export-cancel-job",
                    locale.pick("Cancel export", "Annuler l’exportation").into(),
                    Reader::cancel_export,
                    cx,
                ));
        }

        if let Some(review) = &self.minutes {
            return panel.child(review.render(self.options.kind, cx));
        }
        if let Some(share) = &self.notebook_share {
            return panel.child(share.render(cx));
        }
        panel = panel.child(button(
            "review-minutes",
            locale
                .pick(
                    "Review minutes for sharing…",
                    "Relire le compte rendu à partager…",
                )
                .into(),
            Reader::review_minutes,
            cx,
        ));

        let mut formats = div().flex().flex_wrap().gap_2();
        for (index, kind) in [
            ExportKind::Word,
            ExportKind::Pdf,
            ExportKind::Markdown,
            ExportKind::Text,
            ExportKind::SessionArchive,
        ]
        .into_iter()
        .enumerate()
        {
            formats = formats.child(option_button(
                ("export-format", index),
                format!(
                    "{} · .{}",
                    match kind {
                        ExportKind::Word => locale.pick("Word", "Word"),
                        ExportKind::Pdf => "PDF",
                        ExportKind::Markdown => locale.pick("Markdown", "Markdown"),
                        ExportKind::Text => locale.pick("Plain text", "Texte brut"),
                        ExportKind::SessionArchive =>
                            locale.pick("Session archive", "Archive de session"),
                    },
                    kind.extension()
                ),
                self.options.kind == kind,
                move |reader, cx| reader.set_export_options(cx, |options| options.kind = kind),
                cx,
            ));
        }
        panel = panel.child(formats);
        if self.options.kind == ExportKind::SessionArchive {
            panel = panel.child(div().text_sm().child(locale.pick("Includes retained audio, original media, all transcript versions, and integrity seals.", "Inclut l’audio conservé, le média d’origine, toutes les versions de la transcription et les sceaux d’intégrité.")));
        } else {
            panel = panel.child(self.document_options(cx));
        }
        panel = panel.child(div().text_sm().child(locale.pick(
            "A full notebook backup includes private notes, every transcript version, original and retained audio, and meeting details. The archive is unencrypted; store it somewhere you control.",
            "Une sauvegarde complète inclut les notes privées, toutes les versions de transcription, les médias d’origine et conservés, ainsi que les détails de réunion. L’archive n’est pas chiffrée ; conservez-la dans un emplacement que vous contrôlez.",
        )));
        panel.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(button(
                    "export-save",
                    locale
                        .pick("Choose where to save", "Choisir où enregistrer")
                        .into(),
                    Reader::save_export,
                    cx,
                ))
                .child(button(
                    "export-full-backup",
                    locale
                        .pick("Full notebook backup…", "Sauvegarde complète du carnet…")
                        .into(),
                    Reader::save_notebook_backup,
                    cx,
                ))
                .child(button(
                    "export-drive-backup",
                    locale
                        .pick("Back up to Google Drive…", "Sauvegarder sur Google Drive…")
                        .into(),
                    Reader::drive_export,
                    cx,
                ))
                .child(button(
                    "export-back",
                    locale.pick("Back", "Retour").into(),
                    Reader::close_export,
                    cx,
                )),
        )
    }

    fn document_options(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut stamps = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(locale.pick("Timestamps", "Horodatages"));
        for (index, (style, label)) in [
            (
                TimestampStyle::Elapsed,
                locale.pick("Elapsed", "Temps écoulé"),
            ),
            (
                TimestampStyle::Clock,
                locale.pick("Time of day", "Heure de la journée"),
            ),
            (TimestampStyle::Hidden, locale.pick("Hidden", "Masqués")),
        ]
        .into_iter()
        .enumerate()
        {
            if style == TimestampStyle::Hidden && self.excerpt.is_some() {
                continue;
            }
            let selected = self.options.timestamps == style
                || (style == TimestampStyle::Elapsed
                    && self.excerpt.is_some()
                    && self.options.timestamps == TimestampStyle::Hidden);
            stamps = stamps.child(option_button(
                ("export-stamps", index),
                label.into(),
                selected,
                move |reader, cx| {
                    reader.set_export_options(cx, |options| options.timestamps = style)
                },
                cx,
            ));
        }

        let mut options = div().flex().flex_col().gap_2().child(stamps);
        if self.options.timestamps != TimestampStyle::Hidden || self.excerpt.is_some() {
            let mut cadence = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(locale.pick("Repeat stamps", "Répéter les horodatages"));
            for interval in [0u64, 10_000, 15_000, 30_000, 60_000] {
                cadence = cadence.child(option_button(
                    ("export-cadence", interval),
                    if interval == 0 {
                        locale.pick("At each turn", "À chaque tour").into()
                    } else {
                        format!("{} {}", interval / 1000, locale.pick("sec", "s"))
                    },
                    self.options.cadence_ms == interval,
                    move |reader, cx| {
                        reader.set_export_options(cx, |options| options.cadence_ms = interval)
                    },
                    cx,
                ));
            }
            options = options.child(cadence);
        }

        if matches!(self.options.kind, ExportKind::Word | ExportKind::Pdf) {
            let mut paper = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(locale.pick("Paper", "Papier"));
            for (index, (size, label)) in [
                (PaperSize::A4, "A4"),
                (PaperSize::Letter, locale.pick("Letter", "Lettre")),
            ]
            .into_iter()
            .enumerate()
            {
                paper = paper.child(option_button(
                    ("export-paper", index),
                    label.into(),
                    self.options.paper == size,
                    move |reader, cx| reader.set_export_options(cx, |options| options.paper = size),
                    cx,
                ));
            }
            options = options.child(paper);
        }

        options = options.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(button(
                    "export-markers",
                    if self.options.include_markers {
                        locale.pick(
                            "Recording events included",
                            "Événements d’enregistrement inclus",
                        )
                    } else {
                        locale.pick(
                            "Recording events hidden",
                            "Événements d’enregistrement masqués",
                        )
                    }
                    .into(),
                    |reader, cx| {
                        reader.set_export_options(cx, |options| {
                            options.include_markers = !options.include_markers
                        })
                    },
                    cx,
                ))
                .child(button(
                    "export-summary",
                    if self.options.include_summary {
                        locale.pick("Assistant summary included", "Résumé de l’assistant inclus")
                    } else {
                        locale.pick(
                            "Include assistant summary",
                            "Inclure le résumé de l’assistant",
                        )
                    }
                    .into(),
                    |reader, cx| {
                        reader.set_export_options(cx, |options| {
                            options.include_summary = !options.include_summary
                        })
                    },
                    cx,
                ))
                .child(button(
                    "export-range",
                    if self.excerpt.is_some() {
                        locale.pick("Use entire transcript", "Utiliser toute la transcription")
                    } else {
                        locale.pick("Export a time range", "Exporter une plage horaire")
                    }
                    .into(),
                    Reader::toggle_export_excerpt,
                    cx,
                )),
        );
        if let Some((from, to)) = &self.excerpt {
            options = options
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(locale.pick("From", "De"))
                        .child(from.clone())
                        .child(locale.pick("To", "À"))
                        .child(to.clone()),
                )
                .child(div().text_sm().child(
                    locale.pick("Use elapsed time. The export includes every complete turn the range overlaps.", "Utilisez le temps écoulé. L’exportation inclut chaque tour complet chevauchant la plage."),
                ));
        }
        options
    }
}

impl NotebookShare {
    fn render(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let includes = locale.pick(
            "The ZIP contains saved notes and marked moments.",
            "Le ZIP contient les notes enregistrées et les moments marqués.",
        );
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("notebook-share-scope")
                    .role(Role::Status)
                    .aria_label(includes)
                    .child(includes),
            )
            .when(self.images, |panel| {
                panel.child(
                    div().flex().child(button(
                        "notebook-share-images",
                        if self.options.include_slide_images {
                            locale.pick(
                                "✓ Include slide images",
                                "✓ Inclure les images des diapositives",
                            )
                        } else {
                            locale.pick(
                                "Include slide images",
                                "Inclure les images des diapositives",
                            )
                        }
                        .into(),
                        |reader, cx| {
                            reader.set_notebook_share(cx, |options| {
                                options.include_slide_images = !options.include_slide_images;
                            })
                        },
                        cx,
                    )),
                )
            })
            .when(self.slide_text, |panel| {
                panel.child(
                    div().flex().child(button(
                        "notebook-share-slide-text",
                        if self.options.include_slide_text {
                            locale.pick(
                                "✓ Include recognized slide text",
                                "✓ Inclure le texte reconnu des diapositives",
                            )
                        } else {
                            locale.pick(
                                "Include recognized slide text",
                                "Inclure le texte reconnu des diapositives",
                            )
                        }
                        .into(),
                        |reader, cx| {
                            reader.set_notebook_share(cx, |options| {
                                options.include_slide_text = !options.include_slide_text;
                            })
                        },
                        cx,
                    )),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        "save-notebook-zip",
                        locale
                            .pick("Save notebook ZIP", "Enregistrer le ZIP du carnet")
                            .into(),
                        Reader::save_export,
                        cx,
                    ))
                    .child(button(
                        "close-notebook-share",
                        locale.pick("Back", "Retour").into(),
                        Reader::close_export,
                        cx,
                    )),
            )
    }
}

fn option_button(
    id: impl Into<gpui::ElementId>,
    label: String,
    selected: bool,
    activate: impl Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let selected_color = colors(cx).selected;
    button(id, label, activate, cx)
        .aria_toggled(if selected {
            gpui::Toggled::True
        } else {
            gpui::Toggled::False
        })
        .when(selected, |choice| choice.bg(selected_color))
}

impl Reader {
    pub(super) fn render_export_filename_settings(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let title = locale.pick("Export filename", "Nom des fichiers exportés");
        let section = div().flex().flex_col().gap_2().child(
            div()
                .id("export-filename-settings")
                .role(Role::Heading)
                .aria_level(3)
                .aria_label(title)
                .child(title),
        );
        if let Some(editor) = &self.export_filename_editor {
            section.child(div().text_sm().child(locale.pick(
                "Use {title}, {date}, {time}, {matter} (collection), {version}, or {id} for transcript filenames.",
                "Utilisez {title}, {date}, {time}, {matter} (collection), {version} ou {id} pour nommer vos transcriptions.",
            )))
            .child(editor.clone())
            .child(div().flex().flex_wrap().gap_2()
                .child(button("save-export-filename", locale.pick("Save filename template", "Enregistrer le modèle de nom").into(), Reader::save_export_filename, cx))
                .child(button("cancel-export-filename", locale.pick("Cancel", "Annuler").into(), |reader, cx| {
                    reader.export_filename_editor = None;
                    cx.notify();
                }, cx)))
        } else {
            section
                .child(div().text_sm().child(self.export_filename_template.clone()))
                .child(button(
                    "edit-export-filename",
                    locale
                        .pick("Edit filename template…", "Modifier le modèle de nom…")
                        .into(),
                    |reader, cx| {
                        reader.export_filename_editor = Some(cx.new(|cx| {
                            TextEntry::localized_with_value(
                                cx.focus_handle(),
                                "Filename template",
                                "Modèle de nom",
                                &reader.export_filename_template,
                            )
                        }));
                        cx.notify();
                    },
                    cx,
                ))
        }
    }

    pub(super) fn save_notebook_backup(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(book) = &self.notebook else { return };
        let Some(session) = self.local_path.clone().or_else(|| {
            self.snapshot
                .as_ref()
                .map(|directory| directory.path().join("notebook"))
        }) else {
            return;
        };
        let locale = language(cx);
        let filename = export_filename(
            &book.title,
            locale.pick("full backup", "sauvegarde complète"),
            "",
            "zip",
        );
        let directory = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let picked = cx.prompt_for_new_path(&directory, Some(&filename));
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = match picked.await {
                Ok(Ok(Some(path))) => {
                    cx.background_spawn(async move {
                        localscribe_notebook::backup::export_backup(&session, &path)?;
                        Ok::<_, io::Error>(Some(path))
                    })
                    .await
                }
                Ok(Ok(None)) => Ok(None),
                _ => Err(io::Error::other(locale.pick(
                    "The system save dialog could not be opened.",
                    "Impossible d’ouvrir la boîte de dialogue d’enregistrement.",
                ))),
            };
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(Some(path)) => {
                        reader.export_dialog = None;
                        reader.status = format!(
                            "{} {}",
                            language(cx).pick(
                                "Full notebook backup saved to",
                                "Sauvegarde complète enregistrée dans"
                            ),
                            path.display()
                        );
                    }
                    Ok(None) => {}
                    Err(error) => {
                        reader.status = format!(
                            "{} {error}",
                            language(cx).pick(
                                "Could not create notebook backup:",
                                "Impossible de créer la sauvegarde du carnet :"
                            )
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_export_filename(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.export_filename_editor else {
            return;
        };
        let template = editor.read(cx).value().trim();
        if template.is_empty() || template.chars().count() > 200 {
            self.status = language(cx)
                .pick(
                    "Enter a filename template with 1 to 200 characters.",
                    "Saisissez un modèle de nom de 1 à 200 caractères.",
                )
                .into();
            cx.notify();
            return;
        }
        let previous = std::mem::replace(&mut self.export_filename_template, template.to_owned());
        match self.try_save_preferences() {
            Ok(()) => {
                self.export_filename_editor = None;
                self.status.clear();
            }
            Err(error) => {
                self.export_filename_template = previous;
                self.status = language(cx).pick(
                    format!("Could not save your app settings. {error}"),
                    format!("Impossible d’enregistrer les paramètres de l’application. {error}"),
                );
            }
        }
        cx.notify();
    }

    pub(super) fn share_minutes(&mut self, cx: &mut Context<Self>) {
        self.show_export(cx);
        if self.export_dialog.is_some() {
            self.review_minutes(cx);
        }
    }

    pub(super) fn show_export(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() || self.notebook.is_none() {
            return;
        }
        self.export_dialog = Some(ExportDialog {
            loading_minutes: false,
            minutes: None,
            options: self.export_options,
            excerpt: None,
            notebook_share: None,
            cancelled: None,
        });
        self.playback = None;
        self.status.clear();
        cx.notify();
    }

    pub(super) fn show_notebook_share(&mut self, cx: &mut Context<Self>) {
        let Some(book) = &self.notebook else { return };
        if self.loading || self.editing_notebook() || self.export_dialog.is_some() {
            return;
        }
        self.export_dialog = Some(ExportDialog {
            loading_minutes: false,
            minutes: None,
            options: self.export_options,
            excerpt: None,
            notebook_share: Some(NotebookShare {
                options: NotebookShareOptions::default(),
                images: !book.slides.is_empty(),
                slide_text: book.slides.iter().any(|slide| {
                    slide
                        .ocr_text
                        .as_deref()
                        .is_some_and(|text| !text.trim().is_empty())
                }),
            }),
            cancelled: None,
        });
        self.playback = None;
        self.status.clear();
        cx.notify();
    }

    fn set_notebook_share(
        &mut self,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut NotebookShareOptions),
    ) {
        if let Some(share) = self
            .export_dialog
            .as_mut()
            .filter(|dialog| !dialog.running())
            .and_then(|dialog| dialog.notebook_share.as_mut())
        {
            update(&mut share.options);
            self.status.clear();
            cx.notify();
        }
    }

    fn set_export_options(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut ExportOptions),
    ) {
        if let Some(dialog) = &mut self.export_dialog {
            change(&mut dialog.options);
            self.status.clear();
            cx.notify();
        }
    }

    fn toggle_export_excerpt(&mut self, cx: &mut Context<Self>) {
        let (Some(dialog), Some(book)) = (&mut self.export_dialog, &self.notebook) else {
            return;
        };
        dialog.excerpt = if dialog.excerpt.is_some() {
            None
        } else {
            let duration = book
                .transcript
                .iter()
                .map(|row| row.end_ms)
                .max()
                .unwrap_or(0)
                .max(book.duration_ms);
            Some((
                cx.new(|cx| {
                    TextEntry::with_value(
                        cx.focus_handle(),
                        language(cx).pick("Start time", "Heure de début"),
                        "00:00:00",
                    )
                }),
                cx.new(|cx| {
                    TextEntry::with_value(
                        cx.focus_handle(),
                        language(cx).pick("End time", "Heure de fin"),
                        timestamp_input(duration),
                    )
                }),
            ))
        };
        self.status.clear();
        cx.notify();
    }

    fn close_export(&mut self, cx: &mut Context<Self>) {
        if !self.export_running() {
            self.export_dialog = None;
            self.status.clear();
            cx.notify();
        }
    }

    pub(super) fn export_running(&self) -> bool {
        self.collection_export_running()
            || self
                .export_dialog
                .as_ref()
                .is_some_and(ExportDialog::running)
    }

    fn cancel_export(&mut self, cx: &mut Context<Self>) {
        if let Some(cancelled) = self
            .export_dialog
            .as_ref()
            .and_then(|dialog| dialog.cancelled.as_ref())
        {
            cancelled.store(true, Ordering::Relaxed);
            self.status = language(cx)
                .pick("Cancelling export…", "Annulation de l’exportation…")
                .into();
            cx.notify();
        }
    }

    fn save_export(&mut self, cx: &mut Context<Self>) {
        let library = self.notebook_library_path();
        let (Some(dialog), Some(book)) = (&mut self.export_dialog, &self.notebook) else {
            return;
        };
        if self.loading {
            return;
        }
        let session = self.local_path.clone().or_else(|| {
            self.snapshot
                .as_ref()
                .map(|directory| directory.path().join("notebook"))
        });
        let Some(session) = session else { return };
        let options = dialog.options;
        let minutes = dialog.minutes.as_ref().map(|review| review.preview.clone());
        let share = dialog.notebook_share.as_ref().map(|share| share.options);
        let version = book.active_version.clone();
        let locale = language(cx);
        let excerpt = match &dialog.excerpt {
            Some((from, to)) if options.kind != ExportKind::SessionArchive => {
                let from = parse_elapsed(from.read(cx).value());
                let to = parse_elapsed(to.read(cx).value());
                match (from, to) {
                    (Some(from_ms), Some(to_ms)) if from_ms < to_ms => {
                        Some(ExcerptRange { from_ms, to_ms })
                    }
                    _ => {
                        self.status = locale.pick("Enter a start and a later end time, such as 00:01:30.", "Saisissez une heure de début et une heure de fin ultérieure, par exemple 00:01:30.").into();
                        cx.notify();
                        return;
                    }
                }
            }
            _ => None,
        };
        let filename = if minutes.is_some() {
            export_filename(
                &book.title,
                locale.pick("minutes", "compte rendu"),
                "",
                options.kind.extension(),
            )
        } else if share.is_some() {
            export_filename(&book.title, locale.pick("notebook", "carnet"), "", "zip")
        } else {
            let first_collection = book
                .matter_ids
                .first()
                .and_then(|id| {
                    library.as_deref().and_then(|root| {
                        localscribe_notebook::matters::open(root, id).ok().flatten()
                    })
                })
                .map(|matter| {
                    match matter
                        .reference
                        .filter(|reference| !reference.trim().is_empty())
                    {
                        Some(reference) => format!("{} ({reference})", matter.name),
                        None => matter.name,
                    }
                });
            suggested_filename(
                book,
                &self.export_filename_template,
                first_collection.as_deref(),
                options.kind,
                excerpt.is_some(),
                locale,
            )
        };
        let directory = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let picked = cx.prompt_for_new_path(&directory, Some(&filename));
        let cancelled = Arc::new(AtomicBool::new(false));
        dialog.cancelled = Some(Arc::clone(&cancelled));
        self.loading = true;
        self.status.clear();
        cx.notify();

        cx.spawn(async move |reader, cx| {
            let result = match picked.await {
                Ok(Ok(Some(path))) => {
                    cx.background_spawn(async move {
                        if let Some(minutes) = minutes {
                            localscribe_notebook::exports::export_minutes(
                                &session,
                                &minutes,
                                &path,
                                options.kind,
                                options.paper,
                                locale.pick(false, true),
                                &cancelled,
                            )?;
                        } else if let Some(share) = share {
                            share_notebook(&session, &path, share, &cancelled)?;
                        } else {
                            export_session(
                                &session, &version, &path, options, excerpt, &cancelled,
                            )?;
                        }
                        Ok(Some(path))
                    })
                    .await
                }
                Ok(Ok(None)) => Ok(None),
                _ => Err(io::Error::other(locale.pick(
                    "The system save dialog could not be opened.",
                    "Impossible d’ouvrir la boîte de dialogue d’enregistrement.",
                ))),
            };
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if let Some(dialog) = &mut reader.export_dialog {
                    dialog.cancelled = None;
                }
                match result {
                    Ok(Some(path)) => {
                        reader.export_dialog = None;
                        reader.status = format!(
                            "{} {}",
                            if share.is_some() {
                                locale
                                    .pick("Notebook ZIP saved to", "ZIP du carnet enregistré dans")
                            } else {
                                locale.pick("Exported to", "Exporté vers")
                            },
                            path.display()
                        );
                        if share.is_none() {
                            reader.export_options = options;
                            reader.save_preferences();
                        }
                    }
                    Ok(None) => reader.status.clear(),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        reader.status = locale
                            .pick("Export cancelled.", "Exportation annulée.")
                            .into();
                    }
                    Err(error) => {
                        reader.note_io_error(crate::diagnostics::Operation::Export, &error);
                        reader.status = format!(
                            "{} {error}",
                            locale.pick("Could not export.", "Impossible d’exporter.")
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

pub(super) fn timestamp_input(ms: u64) -> String {
    if ms.is_multiple_of(1000) {
        elapsed_stamp(ms)
    } else {
        format!("{}.{:03}", elapsed_stamp(ms), ms % 1000)
    }
}

fn suggested_filename(
    notebook: &Notebook,
    template: &str,
    collection: Option<&str>,
    kind: ExportKind,
    excerpt: bool,
    locale: crate::appearance::Language,
) -> String {
    if kind == ExportKind::SessionArchive {
        let id = safe_stem(&notebook.id);
        return format!("{id}.zip");
    }
    let offset = FixedOffset::east_opt(notebook.utc_offset_minutes.saturating_mul(60));
    let start = notebook
        .started_at_utc
        .as_deref()
        .and_then(|date| DateTime::parse_from_rfc3339(date).ok())
        .map(|date| offset.map_or(date, |offset| date.with_timezone(&offset)));
    let date = start
        .map(|time| time.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let time = start
        .map(|time| time.format("%H%M").to_string())
        .unwrap_or_default();
    let tokens = [
        ("title", notebook.title.as_str()),
        ("date", date.as_str()),
        ("time", time.as_str()),
        ("matter", collection.unwrap_or("")),
        ("version", notebook.active_version.as_str()),
        ("id", notebook.id.as_str()),
    ];
    let stem = safe_stem(&expand_template(template, &tokens));
    let suffix = if excerpt {
        locale.pick("-excerpt", "-extrait")
    } else {
        ""
    };
    format!("{stem}{suffix}.{}", kind.extension())
}

fn expand_template(template: &str, tokens: &[(&str, &str)]) -> String {
    let mut remaining = template;
    let mut expanded = String::new();
    while let Some((before, token)) = remaining.split_once('{')
        && let Some((name, after)) = token.split_once('}')
    {
        expanded.push_str(before);
        remaining = after;
        match tokens.iter().find(|(key, _)| *key == name) {
            Some((_, "")) => remaining = remaining.trim_start_matches([' ', '-', '_']),
            Some((_, value)) => expanded.push_str(value),
            None => {
                expanded.push('{');
                expanded.push_str(name);
                expanded.push('}');
            }
        }
    }
    expanded.push_str(remaining);
    expanded.trim_matches([' ', '-', '_']).to_owned()
}

pub(super) fn safe_stem(value: &str) -> String {
    let mut output = String::new();
    for mut ch in value.chars() {
        if ch.is_control() || "<>:\"/\\|?*".contains(ch) {
            ch = '_';
        }
        if output.len() + ch.len_utf8() > 150 {
            break;
        }
        output.push(ch);
    }
    let output = output.trim_matches([' ', '.', '-', '_']);
    if output.is_empty() {
        return "export".into();
    }
    let base = output
        .split('.')
        .next()
        .unwrap_or(output)
        .trim_end()
        .to_ascii_uppercase();
    let suffix = base
        .strip_prefix("COM")
        .or_else(|| base.strip_prefix("LPT"));
    if matches!(base.as_str(), "CON" | "NUL" | "PRN" | "AUX")
        || suffix.is_some_and(|number| {
            matches!(
                number,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    {
        format!("_{output}")
    } else {
        output.to_owned()
    }
}

fn export_filename(title: &str, kind_name: &str, suffix: &str, extension: &str) -> String {
    let safe: String = title
        .chars()
        .take(80)
        .map(|character| {
            if character.is_control() || "<>:\"/\\|?*".contains(character) {
                '-'
            } else {
                character
            }
        })
        .collect();
    let safe = safe.trim_matches([' ', '.', '-']);
    if safe.is_empty() {
        format!("{kind_name}{suffix}.{extension}")
    } else {
        format!("{kind_name}-{safe}{suffix}.{extension}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_template_expands_known_fields_and_keeps_unknown_fields_visible() {
        let tokens = [
            ("matter", ""),
            ("title", "Café / review"),
            ("date", "2026-12-01"),
        ];
        let name = expand_template("{matter} - {title}_{date}_{unknown}", &tokens);
        assert_eq!(safe_stem(&name), "Café _ review_2026-12-01_{unknown}");
        assert_eq!(safe_stem("LPT1.txt"), "_LPT1.txt");
        assert_eq!(safe_stem("...\\"), "export");
        assert!(safe_stem(&"é".repeat(90)).len() <= 150);
    }
}
