mod commitments;
mod today;
mod weekly_review;

use super::local_review::{self, ReviewItem, ReviewReason};
use super::{OpenedFolder, Reader, assistant::SummaryOrigin, button};
use crate::appearance::{Language, colors, language};
use chrono::{DateTime, Local};
use gpui::{Context, Role, div, prelude::*, px};
use sonafolio_notebook::{
    Notebook, NotebookListing, matters,
    search::{SearchHit, SearchSession, first_hit},
};
use sonafolio_recorder::{RecoveryReport, recover_library};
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

#[derive(Clone, Default, PartialEq, Eq)]
enum TagFilter {
    #[default]
    All,
    Named(String),
}

#[derive(Clone, Default)]
struct LibraryView {
    archived_visible: bool,
    collections_visible: bool,
    collection: CollectionFilter,
    tag: TagFilter,
    page: usize,
    commitment_collection: Option<String>,
    commitments_expanded: bool,
    commitments_filter_open: bool,
    weekly_review_expanded: bool,
}

pub(super) struct LocalLibrary {
    root: PathBuf,
    sessions: Vec<NotebookListing>,
    collections: Vec<(String, String)>,
    view: LibraryView,
    query: String,
    matches: BTreeMap<usize, SearchHit>,
    searching: Option<Arc<AtomicBool>>,
    review_queue: Vec<ReviewItem>,
    commitments: Option<commitments::CommitmentList>,
    commitment_scan: Option<Arc<AtomicBool>>,
    commitment_saving: bool,
    weekly_review: Option<weekly_review::WeeklyReview>,
    weekly_review_scan: Option<Arc<AtomicBool>>,
    weekly_review_settings: weekly_review::WeeklyReviewSettings,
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
                    Some(reference) => format!("{}, {reference}", entry.name),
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
        let review_queue = local_review::collect(&sessions);
        let weekly_review_settings = weekly_review::load_settings(&root);
        Ok(Self {
            root,
            sessions,
            collections,
            view: LibraryView::default(),
            query: String::new(),
            matches: BTreeMap::new(),
            searching: None,
            review_queue,
            commitments: None,
            commitment_scan: None,
            commitment_saving: false,
            weekly_review: None,
            weekly_review_scan: None,
            weekly_review_settings,
            recovery,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The sidebar stays independent of searches, tags and collection filters.
    pub(super) fn recent(&self) -> impl Iterator<Item = (usize, &NotebookListing)> {
        self.sessions
            .iter()
            .enumerate()
            .filter(|(_, item)| !item.archived)
            .take(5)
    }

    pub(super) fn visible(&self) -> impl Iterator<Item = (usize, &NotebookListing)> {
        self.sessions.iter().enumerate().filter(|(index, item)| {
            (self.view.archived_visible || !item.archived)
                && match &self.view.collection {
                    CollectionFilter::All => true,
                    CollectionFilter::Unassigned => item.matter_ids.is_empty(),
                    CollectionFilter::Named(id) => item.matter_ids.contains(id),
                }
                && match &self.view.tag {
                    TagFilter::All => true,
                    TagFilter::Named(tag) => item
                        .tags
                        .iter()
                        .any(|saved| saved.eq_ignore_ascii_case(tag)),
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
                return locale.message(
                    "could-not-check-for-interrupted-recordings",
                    &[("error", (error).to_string())],
                );
            }
        };
        let mut status = match report.recovered.len() {
            0 => String::new(),
            1 => locale.text("recovered-one-recording").to_owned(),
            count => locale.message("recovered-recordings", &[("count", (count).to_string())]),
        };
        if let Some(issue) = report.issues.first() {
            if !status.is_empty() {
                status.push(' ');
            }
            let folder = issue.path.display();
            let error = &issue.error;
            status.push_str(&locale.message(
                "a-recording-needs-attention-in",
                &[
                    ("folder", (folder).to_string()),
                    ("error", (error).to_string()),
                ],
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
        if let Some(scanning) = &self.commitment_scan {
            scanning.store(true, Ordering::Relaxed);
        }
    }
}

pub(super) fn restore_into(archive: &Path, library: &Path) -> io::Result<PathBuf> {
    restore_into_cancellable(archive, library, &AtomicBool::new(false))
}

pub(super) fn restore_into_cancellable(
    archive: &Path,
    library: &Path,
    cancel: &AtomicBool,
) -> io::Result<PathBuf> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Drive restore cancelled.",
        ));
    }
    match std::fs::create_dir_all(library) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    if !std::fs::symlink_metadata(library)?.file_type().is_dir()
        || library.join("session.json").try_exists()?
        || library.join("library-id").try_exists()?
    {
        return Err(io::Error::other(
            "Choose a local notebook library to restore this backup.",
        ));
    }
    let sessions = library.join("sessions");
    match std::fs::create_dir(&sessions) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if !std::fs::symlink_metadata(&sessions)?.file_type().is_dir() {
                return Err(io::Error::other(
                    "The library sessions path is not a directory.",
                ));
            }
        }
        Err(error) => return Err(error),
    }
    sonafolio_notebook::backup::restore_backup_cancellable(archive, &sessions, cancel)
}

impl Reader {
    pub(super) fn restore_notebook_backup(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(library) = &self.local_library else {
            return;
        };
        let root = library.root().to_owned();
        let locale = language(cx);
        let selection = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(locale.text("choose-a-sonafolio-notebook-backup").into()),
        });
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = match selection.await {
                Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                    Some(archive) => {
                        let source = archive.clone();
                        let result = cx
                            .background_spawn(async move { restore_into(&source, &root) })
                            .await;
                        match result {
                            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                                let prompt = reader.update(cx, |_, cx| {
                                    cx.prompt_for_paths(gpui::PathPromptOptions {
                                    files: false, directories: true, multiple: false,
                                    prompt: Some(locale.text("meeting-already-here-choose-another-library-folder").into()),
                                })
                                });
                                match prompt {
                                    Ok(picker) => match picker.await {
                                        Ok(Ok(Some(folders))) => match folders.into_iter().next() {
                                            Some(target) => cx
                                                .background_spawn(async move {
                                                    restore_into(&archive, &target)
                                                })
                                                .await
                                                .map(Some),
                                            None => Ok(None),
                                        },
                                        Ok(Ok(None)) => Ok(None),
                                        _ => Err(io::Error::other(
                                            "The library folder picker could not be opened.",
                                        )),
                                    },
                                    Err(_) => return,
                                }
                            }
                            other => other.map(Some),
                        }
                    }
                    None => Ok(None),
                },
                Ok(Ok(None)) => Ok(None),
                _ => Err(io::Error::other(
                    "The system file picker could not be opened.",
                )),
            };
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(Some(path)) => {
                        reader.status = format!(
                            "{} {}",
                            language(cx).text("restored-as"),
                            path.display()
                        );
                        reader.open_folder_from_launch(path, cx);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        reader.status = format!(
                            "{} {error}",
                            language(cx).text("could-not-restore-notebook-backup")
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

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

    pub(super) fn render_local_library(
        &self,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let palette = colors(cx);
        let mut panel = div().flex().flex_col().gap_3().min_h_0().flex_1().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(crate::workspace::heading(
                    "local-library-title",
                    locale.text("meetings"),
                ))
                .child(button(
                    "library-options",
                    if self.library_options {
                        locale.text("hide-library-tools")
                    } else {
                        locale.text("library-tools")
                    }
                    .into(),
                    |r, c| {
                        r.library_options = !r.library_options;
                        c.notify();
                    },
                    cx,
                )),
        );
        let Some(library) = &self.local_library else {
            return panel;
        };
        let archives_label = if library.view.archived_visible {
            locale.text("hide-archived")
        } else {
            locale.text("show-archived")
        };
        panel = panel
            .child(div().w_full().child(self.library_filter_input.clone()))
            .child(
                crate::controls::action_row()
                    .child(button(
                        "library-search",
                        locale.text("search-across-meetings").into(),
                        Reader::show_search,
                        cx,
                    ))
                    .child(button(
                        "ask-library",
                        locale.text("ask-library").into(),
                        Reader::ask_library,
                        cx,
                    ))
                    .child(button(
                        "library-collections",
                        locale.text("collections").into(),
                        Reader::show_collections,
                        cx,
                    ))
                    .when(!self.recording.busy_with_audio(), |s| {
                        s.child(button(
                            "library-import",
                            locale.text("import-media").into(),
                            Reader::show_import_setup,
                            cx,
                        ))
                    }),
            )
            .when(self.library_options, |p| {
                p.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .child(button(
                            "library-shared-folder",
                            locale.text("open-shared-notebooks").into(),
                            Reader::open_shared_folder,
                            cx,
                        ))
                        .child(button(
                            "library-open-folder",
                            locale.text("open-folder").into(),
                            Reader::open,
                            cx,
                        ))
                        .when(!library.collections.is_empty(), |row| {
                            row.child(button(
                                "library-toggle-collection",
                                if library.view.collections_visible {
                                    locale.text("hide-collections-filter")
                                } else {
                                    locale.text("filter-by-collection")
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
                            language(cx).text("refresh").into(),
                            Reader::return_to_local_library,
                            cx,
                        ))
                        .child(button(
                            "import-transcript",
                            language(cx).text("import-transcript").into(),
                            Reader::start_transcript_import,
                            cx,
                        ))
                        .child(button(
                            "restore-notebook-backup",
                            locale.text("restore-backup").into(),
                            Reader::restore_notebook_backup,
                            cx,
                        ))
                        .child(button(
                            "local-archives",
                            archives_label.into(),
                            Reader::toggle_archived,
                            cx,
                        )),
                )
            })
            .when_some(self.transcript_import.as_ref(), |panel, dialog| {
                panel.child(dialog.render(cx))
            })
            .when(library.view.collections_visible, |panel| {
                panel.child(library.render_collections(cx))
            })
            .when(
                self.library_options && library.sessions.iter().any(|item| !item.tags.is_empty()),
                |panel| panel.child(library.render_tag_filter(cx)),
            )
            .when(
                self.library_options && !library.review_queue.is_empty(),
                |panel| panel.child(library.render_review_queue(cx)),
            );
        let mut entries = div()
            .id("local-recordings")
            .track_scroll(&self.library_scroll)
            .flex()
            .flex_col()
            .gap_2()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll();
        let count = library.visible().count();
        let page_count = count.div_ceil(PAGE_SIZE);
        let page = library.page_index(count);
        let today = Local::now().date_naive();
        let mut previous_day = None;
        for (index, item) in library.page_rows(page) {
            let time = listing_time(item);
            let day = time.map(|t| t.date_naive());
            if previous_day != Some(day) {
                let label = today::day_label(day, today, locale);
                entries = entries.child(
                    div()
                        .id(("meetings-day", index))
                        .role(Role::Heading)
                        .aria_level(2)
                        .aria_label(label.clone())
                        .pt_3()
                        .pb_1()
                        .text_sm()
                        .text_color(palette.muted)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(label),
                );
                previous_day = Some(day);
            }
            let shortcut = (!narrow)
                .then(|| self.listing_summary_action(item, index, SummaryOrigin::Recordings, cx))
                .flatten();
            let mut description = div()
                .min_w_0()
                .flex_1()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(item.title.clone()),
                )
                .child(crate::controls::metadata(listing_details(item, locale), cx));
            if !item.tags.is_empty() {
                description = description.child(
                    div().text_xs().text_color(palette.muted).child(
                        item.tags
                            .iter()
                            .map(|t| format!("#{t}"))
                            .collect::<Vec<_>>()
                            .join("   "),
                    ),
                );
            }
            let entry = crate::workspace::action(
                ("local-recording", index),
                item.title.clone(),
                move |r, c| r.open_local_session(index, false, c),
                cx,
            )
            .flex()
            .items_center()
            .gap_3()
            .p_3()
            .flex_1()
            .min_w_0()
            .rounded_md()
            .hover(|s| s.bg(palette.selected))
            .focus_visible(|s| s.border_1().border_color(palette.accent))
            .child(
                div()
                    .size(gpui::px(38.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .bg(palette.background)
                    .text_color(palette.accent)
                    .child(crate::workspace::glyph(
                        crate::workspace::icon!("notes"),
                        18.,
                        palette.accent,
                    )),
            )
            .child(description)
            .child(crate::workspace::glyph(
                crate::workspace::icon!("arrow"),
                16.,
                palette.muted,
            ));
            let mut row = div()
                .flex()
                .flex_col()
                .w_full()
                .rounded_lg()
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pr_2()
                        .child(entry)
                        .children(shortcut),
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
            locale.text("checking-transcripts-for-matches")
        } else if library.query.is_empty()
            && library.view.collection == CollectionFilter::All
            && library.view.tag == TagFilter::All
        {
            locale.text("no-meetings-yet")
        } else {
            locale.text("no-recordings-match-these-filters")
        };
        if count == 0 && !library.sessions.is_empty() {
            panel = panel.child(
                div()
                    .id("recording-filter-status")
                    .role(Role::Status)
                    .aria_label(empty)
                    .child(empty),
            );
        }
        if library.sessions.is_empty() {
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_3()
                    .p_5()
                    .rounded_lg()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .font_family(crate::workspace::DISPLAY)
                            .text_size(gpui::px(29.))
                            .child(locale.text("start-your-first-notebook")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette.muted)
                            .child(locale.text("record-a-meeting-or-import-audio")),
                    )
                    .when(!self.recording.busy_with_audio(), |panel| {
                        panel.child(crate::workspace::primary(
                            "empty-library-record",
                            locale.text("new-recording").into(),
                            Reader::show_recording_setup,
                            cx,
                        ))
                    }),
            );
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
                            locale.text("previous-page").into(),
                            move |reader, cx| reader.set_library_page(page - 1, cx),
                            cx,
                        ))
                    })
                    .child(locale.message(
                        "page-of",
                        &[
                            ("display-page", (display_page).to_string()),
                            ("page-count", (page_count).to_string()),
                        ],
                    ))
                    .when(display_page < page_count, |row| {
                        row.child(button(
                            "next-library-page",
                            locale.text("next-page").into(),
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
            self.status = language(cx)
                .text("save-or-cancel-the-note-edit-before")
                .into();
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
        let page = view.page;
        let query = self
            .library_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    LocalLibrary::open(path).map(|mut library| {
                        library.view = view;
                        OpenedFolder::from(library)
                    })
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                reader.show(result, cx);
                if let Some(library) = &mut reader.local_library
                    && query == library.query
                {
                    library.view.page = page;
                }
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

    fn set_library_tag(&mut self, filter: TagFilter, cx: &mut Context<Self>) {
        if let Some(library) = &mut self.local_library {
            library.view.tag = filter;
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
        let scope = library.sessions.clone();
        let root = library.root.clone();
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
                    let catalog = sonafolio_library_index::LibraryIndex::open_read_only(&root).ok();
                    let filter = sonafolio_notebook::search::SearchQuery {
                        text: query.clone(),
                        ..Default::default()
                    };
                    let candidates =
                        crate::library_catalog::candidates(catalog.as_ref(), &scope, &filter, true);
                    paths
                        .into_iter()
                        .take_while(|_| !token.load(Ordering::Relaxed))
                        .filter_map(|(index, path)| {
                            if candidates
                                .as_ref()
                                .is_some_and(|ids| !ids.contains(&scope[index].id))
                            {
                                return None;
                            }
                            if let Some(mut projected) = catalog
                                .as_ref()
                                .and_then(|i| i.projected_session(&scope[index]).ok().flatten())
                            {
                                projected.slides.clear();
                                return first_hit(&projected, &query).map(|hit| (index, hit));
                            }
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

    pub(super) fn open_local_session(
        &mut self,
        index: usize,
        review_minutes: bool,
        cx: &mut Context<Self>,
    ) {
        self.open_session(index, review_minutes, !self.today, cx);
    }

    pub(super) fn open_recent_session(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.loading
            || self.editing_notebook()
            || self.editing_collection()
            || !self.prepare_navigation(crate::workspace::Destination::Meetings, cx)
        {
            return;
        }
        self.close_library_tools(cx);
        self.open_session(index, false, false, cx);
    }

    fn open_session(
        &mut self,
        index: usize,
        review_minutes: bool,
        follow_search: bool,
        cx: &mut Context<Self>,
    ) {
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
        let hit = follow_search
            .then(|| library.matches.get(&index).cloned())
            .flatten();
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
                        let slide = hit
                            .as_ref()
                            .and_then(|hit| crate::library_tools::slide_hit_index(&book, hit));
                        reader.local_path = Some(path);
                        reader.show_notebook(book);
                        reader.slide_index = slide;
                        if slide.is_some() {
                            reader.notebook_tab = crate::workspace::NotebookTab::Presentations;
                        } else if selected.is_some() {
                            reader
                                .select_notebook_tab(crate::workspace::NotebookTab::Transcript, cx);
                        }
                        if let Some(selected) = selected {
                            reader.selected = selected;
                            reader.list.scroll_to_reveal_item(selected);
                        }
                        if review_minutes {
                            reader.show_export(cx);
                            reader.review_minutes(cx);
                        }
                    }
                    Err(error) => {
                        reader.status = language(cx).message(
                            "could-not-open-the-notebook",
                            &[("error", (error).to_string())],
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
    fn render_tag_filter(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let tags: std::collections::BTreeSet<_> = self
            .sessions
            .iter()
            .flat_map(|item| item.tags.iter().cloned())
            .collect();
        let options = std::iter::once((TagFilter::All, locale.text("all-tags").into(), true))
            .chain(
                tags.into_iter()
                    .map(|tag| (TagFilter::Named(tag.clone()), tag.into(), true)),
            )
            .collect();
        crate::controls::select(
            "library-tag-options",
            locale.text("filter-by-tag"),
            Some(self.view.tag.clone()),
            options,
            None,
            Reader::set_library_tag,
            cx,
        )
    }

    fn render_review_queue(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut queue = div()
            .id("local-review-queue")
            .role(Role::Group)
            .aria_label(locale.text("review-queue"))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("local-review-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .text_size(gpui::px(16.))
                    .line_height(gpui::px(22.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(locale.text("needs-review")),
            );
        for (index, item) in self.review_queue.iter().take(20).enumerate() {
            let Some(listing) = self.sessions.get(item.listing_index) else {
                continue;
            };
            let (reason, minutes) = match item.reason {
                ReviewReason::Speakers(count) => (
                    locale.message(
                        "machine-speaker-s-need-a-name",
                        &[("count", (count).to_string())],
                    ),
                    false,
                ),
                ReviewReason::TranscriptUpdated => (
                    locale.text("review-saved-transcript-edits").to_owned(),
                    false,
                ),
                ReviewReason::Minutes => (
                    locale
                        .text("meeting-notes-have-no-current-reviewed-copy")
                        .to_owned(),
                    true,
                ),
            };
            let session_index = item.listing_index;
            queue = queue.child(
                div()
                    .id(("local-review-item", index))
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(div().child(format!("{}, {reason}", listing.title)))
                    .child(button(
                        ("open-review-item", index),
                        if minutes {
                            locale.text("review-minutes")
                        } else {
                            locale.text("open-notebook")
                        }
                        .into(),
                        move |reader, cx| reader.open_local_session(session_index, minutes, cx),
                        cx,
                    )),
            );
        }
        queue
    }

    fn render_collections(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let options = [
            (
                CollectionFilter::All,
                locale.text("all-collections").into(),
                true,
            ),
            (
                CollectionFilter::Unassigned,
                locale.text("no-collection").into(),
                true,
            ),
        ]
        .into_iter()
        .chain(self.collections.iter().map(|(id, name)| {
            (
                CollectionFilter::Named(id.clone()),
                name.clone().into(),
                true,
            )
        }))
        .collect();
        crate::controls::select(
            "library-collection-options",
            locale.text("filter-by-collection"),
            Some(self.view.collection.clone()),
            options,
            None,
            Reader::set_library_collection,
            cx,
        )
    }
}

fn listing_time(item: &NotebookListing) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(item.started_at_utc.as_deref()?)
        .ok()
        .map(|date| date.with_timezone(&Local))
}

fn listing_details(item: &NotebookListing, locale: Language) -> Vec<String> {
    let mut details = Vec::new();
    if let Some(time) = listing_time(item) {
        details.push(time.format("%H:%M").to_string());
    }
    details.push(crate::timestamp(item.duration_ms));
    if let Some(format) = &item.imported_format {
        let imported = locale.text("imported");
        details.push(if format.is_empty() {
            imported.into()
        } else {
            format!("{imported} {format}")
        });
    } else {
        if !item.app.is_empty() {
            details.push(match item.app.as_str() {
                "Manual" => locale.text("manual-recording").into(),
                "Browser" => locale.text("browser").into(),
                app => app.into(),
            });
        }
        if item.system_audio {
            details.push(locale.text("system-audio").into());
        }
    }
    for (flag, label) in [
        (item.archived, locale.text("local-library-archived")),
        (item.recovered, locale.text("recovered")),
        (item.edited, locale.text("edited")),
        (item.diarised, locale.text("speakers-detected")),
    ] {
        if flag {
            details.push(label.into());
        }
    }
    details
}

#[cfg(test)]
mod restore_tests {
    use super::*;
    use std::fs;

    #[test]
    fn recent_meetings_ignore_filters_and_exclude_archives() {
        let temp = tempfile::tempdir().unwrap();
        for n in 1..=7 {
            let folder = temp.path().join("sessions").join(n.to_string());
            fs::create_dir_all(&folder).unwrap();
            let stamp = format!("2026-01-0{n}T10:00:00Z");
            fs::write(folder.join("session.json"),serde_json::json!({"schemaVersion":4,"id":n.to_string(),"startedAtUtc":stamp,"endedAtUtc":stamp}).to_string()).unwrap();
            fs::write(
                folder.join("meta.json"),
                serde_json::json!({"title":format!("Project {n}"),"archived":n==6}).to_string(),
            )
            .unwrap();
        }
        let mut library = LocalLibrary::open(temp.path().to_owned()).unwrap();
        library.query = "unrelated search".into();
        library.view.archived_visible = true;
        assert_eq!(library.visible().count(), 0);
        let recent = library
            .recent()
            .map(|(index, entry)| (index, entry.title.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            recent,
            [
                (0, "Project 7"),
                (2, "Project 5"),
                (3, "Project 4"),
                (4, "Project 3"),
                (5, "Project 2")
            ]
        );
    }

    #[test]
    fn restores_to_a_fresh_local_library() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("session.json"),
            br#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        fs::write(source.join("transcript.jsonl"), b"").unwrap();
        let archive = temp.path().join("backup.zip");
        sonafolio_notebook::backup::export_backup(&source, &archive).unwrap();

        let root = temp.path().join("notebooks/library");
        let restored = restore_into(&archive, &root).unwrap();
        assert_eq!(
            restored,
            root.join("sessions/meeting").canonicalize().unwrap()
        );
        assert_eq!(
            restore_into(&archive, &root).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
    }

    #[test]
    fn rejects_a_notebook_or_shared_store_as_a_restore_root() {
        let root = tempfile::tempdir().unwrap();
        for marker in ["session.json", "library-id"] {
            fs::write(root.path().join(marker), b"").unwrap();
            let error = restore_into(&root.path().join("backup.zip"), root.path()).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("Choose a local notebook library")
            );
            assert!(!root.path().join("sessions").exists());
            fs::remove_file(root.path().join(marker)).unwrap();
        }
    }
}
