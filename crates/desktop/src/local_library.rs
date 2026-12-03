use super::{OpenedFolder, Reader, assistant::SummaryOrigin, button};
use crate::{
    appearance::{Language, colors, language},
    settings::option,
};
use chrono::{DateTime, FixedOffset, Local};
use gpui::{Context, Role, div, prelude::*, px};
use localscribe_notebook::{
    Notebook, NotebookListing, matters,
    search::{SearchHit, SearchSession, first_hit},
};
use localscribe_recorder::{RecoveryReport, recover_library};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const PAGE_SIZE: usize = 40;

#[derive(Clone, Default, PartialEq, Eq)]
enum CollectionFilter {
    #[default]
    All,
    Unassigned,
    Named(String),
}

#[derive(Clone, Default)]
struct LibraryView {
    archived_visible: bool,
    collections_visible: bool,
    collection: CollectionFilter,
    page: usize,
}

pub(super) struct LocalLibrary {
    root: PathBuf,
    sessions: Vec<NotebookListing>,
    collections: Vec<(String, String)>,
    view: LibraryView,
    query: String,
    matches: BTreeMap<usize, SearchHit>,
    searching: Option<Arc<AtomicBool>>,
    recovery: io::Result<RecoveryReport>,
}

impl LocalLibrary {
    pub fn open(root: PathBuf) -> io::Result<Self> {
        let recovery = recover_library(&root);
        let sessions = Notebook::discover(&root)?;
        let names: BTreeMap<_, _> = matters::list(&root)
            .unwrap_or_default()
            .matters
            .into_iter()
            .map(|entry| {
                let name = match entry
                    .reference
                    .filter(|reference| !reference.trim().is_empty())
                {
                    Some(reference) => format!("{} · {reference}", entry.name),
                    None => entry.name,
                };
                (entry.id, name)
            })
            .collect();
        let mut collections: Vec<_> = sessions
            .iter()
            .flat_map(|session| &session.matter_ids)
            .map(|id| (id.clone(), names.get(id).unwrap_or(id).clone()))
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect();
        collections.sort_by(|a, b| {
            a.1.to_lowercase()
                .cmp(&b.1.to_lowercase())
                .then_with(|| a.0.cmp(&b.0))
        });
        Ok(Self {
            root,
            sessions,
            collections,
            view: LibraryView::default(),
            query: String::new(),
            matches: BTreeMap::new(),
            searching: None,
            recovery,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn visible(&self) -> impl Iterator<Item = (usize, &NotebookListing)> {
        self.sessions.iter().enumerate().filter(|(index, item)| {
            (self.view.archived_visible || !item.archived)
                && match &self.view.collection {
                    CollectionFilter::All => true,
                    CollectionFilter::Unassigned => item.matter_ids.is_empty(),
                    CollectionFilter::Named(id) => item.matter_ids.contains(id),
                }
                && (self.query.is_empty()
                    || item.title.to_lowercase().contains(&self.query)
                    || self.matches.contains_key(index))
        })
    }

    fn page_index(&self, count: usize) -> usize {
        self.view
            .page
            .min(count.div_ceil(PAGE_SIZE).saturating_sub(1))
    }

    fn page_rows(&self, page: usize) -> impl Iterator<Item = (usize, &NotebookListing)> {
        self.visible().skip(page * PAGE_SIZE).take(PAGE_SIZE)
    }

    pub(super) fn summary_paths(&self) -> Vec<PathBuf> {
        let page = self.page_index(self.visible().count());
        self.page_rows(page)
            .map(|(_, item)| item.path.clone())
            .collect()
    }

    pub(super) fn recovery(&self) -> &io::Result<RecoveryReport> {
        &self.recovery
    }

    pub fn recovery_status(&self, locale: Language) -> String {
        let report = match &self.recovery {
            Ok(report) => report,
            Err(error) => {
                return locale.pick(
                    format!("Could not check for interrupted recordings. {error}"),
                    format!("Impossible de vérifier les enregistrements interrompus. {error}"),
                );
            }
        };
        let mut status = match report.recovered.len() {
            0 => String::new(),
            1 => locale
                .pick(
                    "Recovered one recording.",
                    "Un enregistrement a été récupéré.",
                )
                .to_owned(),
            count => locale.pick(
                format!("Recovered {count} recordings."),
                format!("{count} enregistrements ont été récupérés."),
            ),
        };
        if let Some(issue) = report.issues.first() {
            if !status.is_empty() {
                status.push(' ');
            }
            let folder = issue.path.display();
            let error = &issue.error;
            status.push_str(&locale.pick(
                format!("A recording needs attention in {folder}. {error}"),
                format!("Un enregistrement nécessite une vérification dans {folder}. {error}"),
            ));
        }
        status
    }
}

impl Drop for LocalLibrary {
    fn drop(&mut self) {
        if let Some(searching) = &self.searching {
            searching.store(true, Ordering::Relaxed);
        }
    }
}

impl Reader {
    pub(super) fn notebook_library_path(&self) -> Option<PathBuf> {
        let sessions = self.local_path.as_ref()?.parent()?;
        (sessions.file_name()? == "sessions")
            .then(|| sessions.parent().map(PathBuf::from))
            .flatten()
    }

    pub(super) fn local_recordings_path(&self) -> Option<PathBuf> {
        self.local_library
            .as_ref()
            .map(|library| library.root.clone())
            .or_else(|| self.notebook_library_path())
    }

    pub(super) fn render_local_library(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let heading = language(cx).pick("Local recordings", "Enregistrements locaux");
        let mut panel = div().flex().flex_col().gap_3().min_h_0().flex_1().child(
            div()
                .id("local-library-title")
                .role(Role::Heading)
                .aria_level(2)
                .aria_label(heading)
                .text_2xl()
                .child(heading),
        );
        let Some(library) = &self.local_library else {
            return panel;
        };
        let locale = language(cx);
        let archives_label = if library.view.archived_visible {
            locale.pick("Hide archived", "Masquer les archives")
        } else {
            locale.pick("Show archived", "Afficher les archives")
        };
        panel = panel
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(self.library_filter_input.clone())
                    .when(!library.collections.is_empty(), |row| {
                        row.child(button(
                            "library-toggle-collection",
                            if library.view.collections_visible {
                                locale.pick(
                                    "Hide collections filter",
                                    "Masquer le filtre par collection",
                                )
                            } else {
                                locale.pick("Filter by collection", "Filtrer par collection")
                            }
                            .into(),
                            |reader, cx| {
                                if let Some(library) = &mut reader.local_library {
                                    library.view.collections_visible =
                                        !library.view.collections_visible;
                                    cx.notify();
                                }
                            },
                            cx,
                        ))
                    })
                    .child(button(
                        "local-refresh",
                        language(cx).pick("Refresh", "Actualiser").into(),
                        Reader::return_to_local_library,
                        cx,
                    ))
                    .child(button(
                        "local-archives",
                        archives_label.into(),
                        Reader::toggle_archived,
                        cx,
                    )),
            )
            .when(library.view.collections_visible, |panel| {
                panel.child(library.render_collections(cx))
            });
        let mut entries = div()
            .id("local-recordings")
            .flex()
            .flex_col()
            .gap_2()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll();
        let count = library.visible().count();
        let page_count = count.div_ceil(PAGE_SIZE);
        let page = library.page_index(count);
        for (index, item) in library.page_rows(page) {
            let shortcut = self.listing_summary_action(item, index, SummaryOrigin::Recordings, cx);
            let actions = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(button(
                    ("local-recording", index),
                    item.title.clone(),
                    move |reader, cx| reader.open_local_session(index, cx),
                    cx,
                ))
                .children(shortcut);
            let mut row = div()
                .flex()
                .flex_col()
                .gap_1()
                .items_start()
                .child(actions)
                .child(
                    div()
                        .text_sm()
                        .text_color(colors(cx).muted)
                        .child(listing_details(item, locale).join(" · ")),
                );
            if let Some(hit) = library.matches.get(&index) {
                row = row.child(
                    div()
                        .text_sm()
                        .text_color(colors(cx).muted)
                        .child(hit.snippet.clone()),
                );
            }
            entries = entries.child(row);
        }
        let empty = if library.searching.is_some() {
            locale.pick(
                "Checking transcripts for matches…",
                "Recherche dans les transcriptions…",
            )
        } else if library.query.is_empty() && library.view.collection == CollectionFilter::All {
            locale.pick(
                "There are no visible recordings in this library.",
                "Aucun enregistrement à afficher dans cette bibliothèque.",
            )
        } else {
            locale.pick(
                "No recordings match these filters.",
                "Aucun enregistrement ne correspond à ces filtres.",
            )
        };
        if count == 0 {
            panel = panel.child(
                div()
                    .id("recording-filter-status")
                    .role(Role::Status)
                    .aria_label(empty)
                    .child(empty),
            );
        }
        if library.sessions.is_empty() {
            panel = panel.child(self.sample_notebook_button(cx));
        }
        panel.child(entries).when(page_count > 1, |panel| {
            let display_page = page + 1;
            panel.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .when(page > 0, |row| {
                        row.child(button(
                            "previous-library-page",
                            locale.pick("Previous page", "Page précédente").into(),
                            move |reader, cx| reader.set_library_page(page - 1, cx),
                            cx,
                        ))
                    })
                    .child(locale.pick(
                        format!("Page {display_page} of {page_count}"),
                        format!("Page {display_page} sur {page_count}"),
                    ))
                    .when(display_page < page_count, |row| {
                        row.child(button(
                            "next-library-page",
                            locale.pick("Next page", "Page suivante").into(),
                            move |reader, cx| reader.set_library_page(page + 1, cx),
                            cx,
                        ))
                    }),
            )
        })
    }

    pub(super) fn return_to_local_library(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        if self.notes_editor.is_some() {
            self.status = language(cx).pick("Save or cancel the note edit before opening the library.", "Enregistrez ou annulez la modification des notes avant d’ouvrir la bibliothèque.").into();
            cx.notify();
            return;
        }
        let Some(path) = self.local_recordings_path() else {
            return;
        };
        let view = self
            .local_library
            .as_ref()
            .map(|library| library.view.clone())
            .unwrap_or_default();
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    LocalLibrary::open(path).map(|mut library| {
                        library.view = view;
                        OpenedFolder::Local(library)
                    })
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                reader.show(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_archived(&mut self, cx: &mut Context<Self>) {
        if let Some(library) = &mut self.local_library {
            library.view.archived_visible = !library.view.archived_visible;
            library.view.page = 0;
            self.refresh_listing_summaries(cx);
            cx.notify();
        }
    }

    fn set_library_collection(&mut self, filter: CollectionFilter, cx: &mut Context<Self>) {
        if let Some(library) = &mut self.local_library {
            library.view.collection = filter;
            library.view.page = 0;
            self.refresh_listing_summaries(cx);
            cx.notify();
        }
    }

    fn set_library_page(&mut self, page: usize, cx: &mut Context<Self>) {
        if let Some(library) = &mut self.local_library {
            library.view.page = page;
            self.refresh_listing_summaries(cx);
            cx.notify();
        }
    }

    pub(super) fn search_local_library(&mut self, cx: &mut Context<Self>) {
        let Some(library) = &mut self.local_library else {
            return;
        };
        let query = self
            .library_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        if query == library.query {
            return;
        }
        if let Some(previous) = library.searching.take() {
            previous.store(true, Ordering::Relaxed);
        }
        library.query.clone_from(&query);
        library.matches.clear();
        library.view.page = 0;
        let paths: Vec<_> = if query.is_empty() {
            Vec::new()
        } else {
            library
                .sessions
                .iter()
                .enumerate()
                .filter(|(_, listing)| !listing.title.to_lowercase().contains(&query))
                .map(|(index, listing)| (index, listing.path.clone()))
                .collect()
        };
        let cancelled = (!paths.is_empty()).then(|| Arc::new(AtomicBool::new(false)));
        library.searching.clone_from(&cancelled);
        self.refresh_listing_summaries(cx);
        cx.notify();
        let Some(cancelled) = cancelled else { return };
        cx.spawn(async move |reader, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let token = cancelled.clone();
            let matches = cx
                .background_spawn(async move {
                    paths
                        .into_iter()
                        .take_while(|_| !token.load(Ordering::Relaxed))
                        .filter_map(|(index, path)| {
                            let notebook = Notebook::open_transcript(&path).ok()?;
                            first_hit(&SearchSession::from(&notebook), &query)
                                .map(|hit| (index, hit))
                        })
                        .collect()
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                if let Some(library) = &mut reader.local_library
                    && library
                        .searching
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &cancelled))
                {
                    library.searching = None;
                    library.matches = matches;
                    reader.refresh_listing_summaries(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_local_session(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(library) = &self.local_library else {
            return;
        };
        let Some(item) = library.sessions.get(index) else {
            return;
        };
        let path = item.path.clone();
        let hit = library.matches.get(&index).cloned();
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { Notebook::open(&path).map(|book| (path, book)) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok((path, book)) => {
                        let selected = hit
                            .as_ref()
                            .and_then(|hit| crate::library_tools::hit_row_index(&book, hit));
                        reader.local_path = Some(path);
                        reader.show_notebook(book);
                        if let Some(selected) = selected {
                            reader.selected = selected;
                            reader.list.scroll_to_reveal_item(selected);
                        }
                    }
                    Err(error) => {
                        reader.status = language(cx).pick(
                            format!("Could not open the notebook. {error}"),
                            format!("Impossible d’ouvrir le carnet. {error}"),
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl LocalLibrary {
    fn render_collections(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut row = div()
            .id("library-collection-options")
            .role(Role::Group)
            .aria_label(locale.pick("Filter by collection", "Filtrer par collection"))
            .flex()
            .flex_wrap()
            .gap_2()
            .max_h(px(100.))
            .overflow_y_scroll();
        for (index, (choice, label)) in [
            (
                CollectionFilter::All,
                locale.pick("All collections", "Toutes les collections"),
            ),
            (
                CollectionFilter::Unassigned,
                locale.pick("No collection", "Sans collection"),
            ),
        ]
        .into_iter()
        .chain(
            self.collections
                .iter()
                .map(|(id, name)| (CollectionFilter::Named(id.clone()), name.as_str())),
        )
        .enumerate()
        {
            row = row.child(option(
                ("local-collection-filter", index),
                label,
                self.view.collection == choice,
                move |reader, cx| reader.set_library_collection(choice.clone(), cx),
                cx,
            ));
        }
        row
    }
}

fn listing_details(item: &NotebookListing, locale: Language) -> Vec<String> {
    let mut details = Vec::new();
    if let Some(date) = item
        .started_at_utc
        .as_deref()
        .and_then(|date| DateTime::parse_from_rfc3339(date).ok())
    {
        if let Some(offset) = item
            .utc_offset_minutes
            .and_then(|minutes| FixedOffset::east_opt(minutes.saturating_mul(60)))
        {
            details.push(
                date.with_timezone(&offset)
                    .format("%Y-%m-%d %H:%M")
                    .to_string(),
            );
        } else {
            details.push(
                date.with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string(),
            );
        }
    }
    details.push(crate::timestamp(item.duration_ms));
    if let Some(format) = &item.imported_format {
        let imported = locale.pick("Imported", "Importé");
        details.push(if format.is_empty() {
            imported.into()
        } else {
            format!("{imported} {format}")
        });
    } else {
        if !item.app.is_empty() {
            details.push(match item.app.as_str() {
                "Manual" => locale
                    .pick("Manual recording", "Enregistrement manuel")
                    .into(),
                "Browser" => locale.pick("Browser", "Navigateur").into(),
                app => app.into(),
            });
        }
        if item.system_audio {
            details.push(locale.pick("System audio", "Audio système").into());
        }
    }
    for (flag, label) in [
        (item.archived, locale.pick("Archived", "Archivé")),
        (item.recovered, locale.pick("Recovered", "Récupéré")),
        (item.edited, locale.pick("Edited", "Modifié")),
        (
            item.diarised,
            locale.pick("Speakers detected", "Intervenants détectés"),
        ),
    ] {
        if flag {
            details.push(label.into());
        }
    }
    details
}
