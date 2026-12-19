//! Local-library search and shared notebook navigation for library tools.
mod document_ask;
mod saved_searches;
mod search_filters;

use super::{
    Reader, assistant_queue::JobHandle, button, collections::CollectionTool,
    preferences::preference_file, semantic_search,
};
use crate::appearance::language;
use crate::text_entry::TextEntry;
use gpui::{Context, Entity, Focusable, Role, Window, div, prelude::*};
use sonafolio_notebook::{
    Notebook, NotebookListing,
    document_import::{self, DocumentMatch},
    search::{self, SearchHit, SearchResult, SearchSession},
};
use std::{
    io,
    path::PathBuf,
    sync::{Arc, mpsc::TryRecvError},
    time::Duration,
};

pub(super) enum LibraryTools {
    Agenda,
    Drive,
    Search(Box<SearchTool>),
    Collections(Box<CollectionTool>),
}

pub(super) struct SearchTool {
    root: PathBuf,
    query: Entity<TextEntry>,
    listings: Vec<NotebookListing>,
    results: Vec<SearchResult>,
    loading: bool,
    message: String,
    needs_focus: bool,
    generation: u64,
    related: Related,
    filters: search_filters::Filters,
    saved: Vec<saved_searches::SavedSearch>,
    saved_open: bool,
    documents: Vec<DocumentMatch>,
    document_page: Option<(String, String)>,
    document_generation: u64,
    document_ask: document_ask::Ask,
    document_ask_job: Option<JobHandle>,
}

#[derive(Default)]
struct Related {
    worker: Option<semantic_search::Worker>,
    waiting: Option<semantic_search::Material>,
    progress: Option<Arc<semantic_search::Progress>>,
    output: Option<semantic_search::Output>,
    notice: Option<RelatedNotice>,
}

enum RelatedNotice {
    Setup,
    Paused,
    Failed,
}

impl Related {
    fn clear_query(&mut self) {
        if let Some(worker) = &self.worker {
            worker.cancel();
        }
        self.waiting = None;
        self.progress = None;
        self.output = None;
        self.notice = None;
    }
}

fn preferences_dir() -> io::Result<PathBuf> {
    preference_file()
        .and_then(|path| path.parent().map(PathBuf::from))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "The app settings folder is unavailable.",
            )
        })
}

impl Reader {
    pub(super) fn show_search(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.notes_editor.is_some() {
            return;
        }
        let Some(root) = self.local_recordings_path() else {
            self.status = language(cx)
                .text("open-a-local-notebook-or-recordings-folder")
                .into();
            cx.notify();
            return;
        };
        let query = cx.new(|cx| {
            TextEntry::localized(cx.focus_handle(), "search-transcripts-speakers-and-slides")
        });
        let filters = search_filters::Filters::new(cx);
        let (saved, message) = match saved_searches::load(&root) {
            Ok(saved) => (saved, String::new()),
            Err(error) => (
                Vec::new(),
                language(cx).message(
                    "could-not-update-saved-searches",
                    &[("error", error.to_string())],
                ),
            ),
        };
        self.tools = Some(LibraryTools::Search(Box::new(SearchTool {
            root,
            query,
            listings: Vec::new(),
            results: Vec::new(),
            loading: false,
            message,
            saved,
            saved_open: false,
            documents: Vec::new(),
            document_page: None,
            document_generation: 0,
            document_ask: document_ask::Ask::new(cx),
            document_ask_job: None,
            needs_focus: true,
            generation: 0,
            related: Related::default(),
            filters,
        })));
        self.playback = None;
        self.status.clear();
        self.refresh_local_setup(cx);
        cx.notify();
    }

    fn pick_search_document(&mut self, cx: &mut Context<Self>) {
        let Some(LibraryTools::Search(tool)) = &mut self.tools else {
            return;
        };
        if tool.loading {
            return;
        }
        let root = tool.root.clone();
        let collection = tool.filters.selected_collection().map(str::to_owned);
        let query_id = tool.query.entity_id();
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(language(cx).text("import-search-document").into()),
        });
        cx.spawn(async move |reader, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let ready = reader
                .update(cx, |r, cx| {
                    let Some(LibraryTools::Search(tool)) = &mut r.tools else {
                        return false;
                    };
                    if tool.query.entity_id() != query_id || tool.loading {
                        return false;
                    }
                    tool.loading = true;
                    tool.message = language(cx).text("reading-search-document").into();
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !ready {
                return;
            }
            let result = cx
                .background_spawn(async move {
                    document_import::import_document(&root, &path, collection.as_deref())
                })
                .await;
            let _ = reader.update(cx, |r, cx| {
                let Some(LibraryTools::Search(tool)) = &mut r.tools else {
                    return;
                };
                if tool.query.entity_id() != query_id {
                    return;
                }
                tool.loading = false;
                tool.message = match result {
                    Ok(doc) => {
                        language(cx).message("search-document-imported", &[("name", doc.title)])
                    }
                    Err(error) => language(cx).message(
                        "could-not-import-search-document",
                        &[("error", error.to_string())],
                    ),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_search_document_page(
        &mut self,
        id: String,
        page: u32,
        title: String,
        cx: &mut Context<Self>,
    ) {
        let Some(LibraryTools::Search(tool)) = &mut self.tools else {
            return;
        };
        let root = tool.root.clone();
        let query_id = tool.query.entity_id();
        tool.document_generation = tool.document_generation.wrapping_add(1);
        let generation = tool.document_generation;
        cx.spawn(async move |reader, cx| {
            let text = cx
                .background_spawn(
                    async move { document_import::read_document_page(&root, &id, page) },
                )
                .await;
            let _ = reader.update(cx, |r, cx| {
                let Some(LibraryTools::Search(tool)) = &mut r.tools else {
                    return;
                };
                if tool.query.entity_id() == query_id && tool.document_generation == generation {
                    match text {
                        Ok(text) => tool.document_page = Some((title, text)),
                        Err(error) => {
                            tool.message = language(cx).message(
                                "could-not-open-document-page",
                                &[("error", error.to_string())],
                            )
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(LibraryTools::Search(tool)) = &mut self.tools
            && tool.needs_focus
        {
            tool.needs_focus = false;
            window.focus(&tool.query.focus_handle(cx), cx);
        }
    }

    pub(super) fn render_library_tools(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        match self.tools.as_ref() {
            Some(LibraryTools::Agenda) => self.render_agenda(cx).into_any_element(),
            Some(LibraryTools::Drive) => self.render_drive(cx).into_any_element(),
            Some(LibraryTools::Search(tool)) => self.render_search(tool, cx).into_any_element(),
            Some(LibraryTools::Collections(tool)) => tool.render(self, cx).into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn render_search(&self, tool: &SearchTool, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_3()
            .min_h_0()
            .flex_1()
            .child(crate::workspace::heading(
                "search-heading",
                language(cx).text("search-meetings"),
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        div()
                            .min_w(gpui::px(160.))
                            .flex_1()
                            .child(tool.query.clone()),
                    )
                    .child(crate::workspace::primary(
                        "search-run",
                        language(cx).text("search").into(),
                        Reader::run_local_search,
                        cx,
                    ))
                    .child(button(
                        "search-add-document",
                        language(cx).text("import-search-document").into(),
                        Reader::pick_search_document,
                        cx,
                    ))
                    .child(button(
                        "search-close",
                        language(cx).text("close").into(),
                        Reader::close_library_tools,
                        cx,
                    )),
            );
        panel = panel
            .child(tool.filters.render(cx))
            .child(self.render_saved_searches(tool, cx));
        if tool.loading {
            panel = panel.child(
                div()
                    .text_sm()
                    .child(language(cx).text("searching-local-sessions")),
            );
        }
        if !tool.message.is_empty() {
            panel = panel.child(
                div()
                    .id("search-message")
                    .role(Role::Status)
                    .text_sm()
                    .child(tool.message.clone()),
            );
        }
        let mut hits_view = div()
            .id("search-results")
            .flex()
            .flex_col()
            .gap_2()
            .min_h_0()
            .overflow_y_scroll();
        let l = language(cx);
        if let Some((heading, page)) = &tool.document_page {
            hits_view = hits_view
                .child(crate::workspace::heading(
                    "document-page-heading",
                    heading.clone(),
                ))
                .child(crate::back_button(
                    "close-document-page",
                    l.text("back-to-search-results").into(),
                    |r, cx| {
                        if let Some(LibraryTools::Search(tool)) = &mut r.tools {
                            tool.document_page = None;
                            tool.document_generation = tool.document_generation.wrapping_add(1);
                            cx.notify();
                        }
                    },
                    cx,
                ))
                .child(div().child(page.clone()));
            return panel.child(hits_view);
        }
        if !tool.documents.is_empty() {
            hits_view = hits_view.child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(l.text("matching-document-pages")),
            );
            for (index, hit) in tool.documents.iter().enumerate() {
                hits_view = hits_view.child(document_ask::document_hit(tool, index, hit, cx));
            }
        }
        if !tool.documents.is_empty() || tool.document_ask.has_selected_pages() {
            hits_view = hits_view.child(document_ask::render(tool, cx));
        }
        if self.local_setup.semantic_enabled() && !tool.results.is_empty() {
            hits_view = hits_view.child(
                div()
                    .id("exact-search-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .text_size(gpui::px(16.))
                    .line_height(gpui::px(22.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(language(cx).text("exact-matches")),
            );
        }
        for (result_index, result) in tool.results.iter().enumerate() {
            let count = result.hits.len();
            let unit = if count == 1 {
                language(cx).text("match")
            } else {
                language(cx).text("matches")
            };
            hits_view = hits_view.child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(crate::appearance::colors(cx).border)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(format!("{}, {count} {unit}", result.session.title,)),
            );
            for (hit_index, hit) in result.hits.iter().enumerate() {
                let timestamp = hit
                    .start_ms
                    .map(timestamp)
                    .unwrap_or_else(|| language(cx).text("time-unavailable").into());
                let label = if hit.slide_id.is_some() {
                    format!(
                        "{timestamp}, {}\n{}",
                        language(cx).text("slide"),
                        hit.snippet
                    )
                } else {
                    let origin = if hit.matches_original_only {
                        language(cx).text("library-tools-value")
                    } else if hit.is_speaker_name_match {
                        language(cx).text("library-tools-value-2")
                    } else {
                        ""
                    };
                    format!("{timestamp}, {}{origin}\n{}", hit.speaker, hit.snippet)
                };
                hits_view = hits_view.child(button(
                    ("search-hit", result_index * 100_000 + hit_index),
                    label,
                    move |reader, cx| reader.open_search_hit(result_index, hit_index, cx),
                    cx,
                ));
            }
        }
        if self.local_setup.semantic_enabled() && tool.generation > 0 && !tool.loading {
            hits_view = hits_view.child(self.render_related(&tool.related, cx));
        }
        panel.child(hits_view)
    }

    fn render_related(&self, related: &Related, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let heading = locale.text("related-passages");
        let mut section = div()
            .id("related-search-results")
            .flex()
            .flex_col()
            .gap_2()
            .mt_3()
            .child(
                div()
                    .id("related-search-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .text_size(gpui::px(16.))
                    .line_height(gpui::px(22.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .aria_label(heading)
                    .child(heading),
            );
        let message = if related.waiting.is_some() {
            Some(locale.text("preparing-local-search").to_owned())
        } else if let Some(progress) = &related.progress {
            let completed = progress.completed();
            let total = progress.total;
            Some(locale.message(
                "searching-for-related-passages-of-recordings",
                &[
                    ("completed", (completed).to_string()),
                    ("total", (total).to_string()),
                ],
            ))
        } else if let Some(output) = &related.output {
            if output.indexed < output.total {
                Some(locale.message(
                    "related-search-covered-of-recordings",
                    &[
                        ("value1", (output.indexed).to_string()),
                        ("value2", (output.total).to_string()),
                    ],
                ))
            } else {
                output
                    .results
                    .is_empty()
                    .then(|| locale.text("no-related-passages-found").into())
            }
        } else {
            match related.notice {
                Some(RelatedNotice::Setup) => {
                    Some(locale.text("set-up-a-local-search-model-to").into())
                }
                Some(RelatedNotice::Paused) => Some(
                    locale
                        .text("related-search-is-paused-during-recording-or")
                        .into(),
                ),
                Some(RelatedNotice::Failed) => Some(
                    locale
                        .text("could-not-search-for-related-passages-check")
                        .into(),
                ),
                None => None,
            }
        };
        if let Some(message) = message {
            section = section.child(
                div()
                    .id("related-search-message")
                    .role(Role::Status)
                    .aria_label(message.clone())
                    .text_sm()
                    .child(message),
            );
        }
        if matches!(
            related.notice,
            Some(RelatedNotice::Setup | RelatedNotice::Failed)
        ) {
            section = section.child(button(
                "open-related-search-settings",
                locale.text("search-settings").into(),
                Reader::show_settings,
                cx,
            ));
        }
        if let Some(output) = &related.output {
            for (index, result) in output.results.iter().enumerate() {
                section = section.child(div().text_base().child(result.title.clone()));
                for (offset, hit) in result.hits.iter().enumerate() {
                    let label = format!(
                        "{}, {}\n{}",
                        hit.start_ms
                            .map(timestamp)
                            .unwrap_or_else(|| language(cx).text("time-unavailable").into()),
                        hit.speaker,
                        hit.snippet
                    );
                    section = section.child(button(
                        (
                            "related-search-hit",
                            index * semantic_search::RESULT_LIMIT + offset,
                        ),
                        label,
                        move |reader, cx| reader.open_related_hit(index, offset, cx),
                        cx,
                    ));
                }
            }
        }
        section
    }

    pub(super) fn close_library_tools(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.tools = None;
        self.refresh_listing_summaries(cx);
        cx.notify();
    }

    pub(super) fn run_local_search(&mut self, cx: &mut Context<Self>) {
        let Some(LibraryTools::Search(tool)) = &mut self.tools else {
            return;
        };
        if tool.loading {
            return;
        }
        let query_text = tool.query.read(cx).value().trim().to_owned();
        if query_text.is_empty() {
            tool.message = language(cx).text("enter-a-word-or-phrase-to-search").into();
            cx.notify();
            return;
        }
        let query = match tool.filters.query(query_text, cx) {
            Ok(query) => query,
            Err(message) => {
                tool.message = message;
                cx.notify();
                return;
            }
        };
        tool.generation = tool.generation.wrapping_add(1);
        let generation = tool.generation;
        tool.loading = true;
        tool.message.clear();
        tool.results.clear();
        tool.documents.clear();
        tool.document_page = None;
        tool.document_generation = tool.document_generation.wrapping_add(1);
        tool.listings.clear();
        tool.related.clear_query();
        let root = tool.root.clone();
        let query_id = tool.query.entity_id();
        let scope = tool.filters.scope(cx);
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let listings = Notebook::discover(&root)?;
                    let sessions: Vec<_> = listings
                        .iter()
                        .filter(|l| search::listing_passes_facets(l, &query))
                        .cloned()
                        .collect();
                    let catalog = sonafolio_library_index::LibraryIndex::open_read_only(&root).ok();
                    let candidates = crate::library_catalog::candidates(
                        catalog.as_ref(),
                        &sessions,
                        &query,
                        false,
                    );
                    let mut projected = Vec::<SearchSession>::new();
                    let mut skipped = 0usize;
                    for listing in &sessions {
                        if candidates
                            .as_ref()
                            .is_some_and(|ids| !ids.contains(&listing.id))
                        {
                            continue;
                        }
                        match crate::library_catalog::projected(catalog.as_ref(), listing) {
                            Ok(session) => projected.push(session),
                            Err(_) => skipped += 1,
                        }
                    }
                    let results = search::search(&projected, &query);
                    let documents = if query.app.is_none()
                        && query.from_utc.is_none()
                        && query.to_utc.is_none()
                    {
                        document_import::search_documents(
                            &root,
                            &query.text,
                            query.matter_id.as_deref(),
                        )
                    } else {
                        Ok(Vec::new())
                    };
                    let material = semantic_search::Material {
                        library: root,
                        known_paths: listings
                            .iter()
                            .map(|listing| listing.path.clone())
                            .collect(),
                        sessions,
                        exact: results
                            .iter()
                            .map(|result| (result.session.session_id.clone(), result.hits.clone()))
                            .collect(),
                        query,
                    };
                    Ok::<_, io::Error>((listings, results, material, skipped, documents))
                })
                .await;
            _ =
                reader.update(cx, |reader, cx| {
                    if let Some(LibraryTools::Search(tool)) = &mut reader.tools
                        && tool.query.entity_id() == query_id
                        && tool.generation == generation
                    {
                        tool.loading = false;
                        match result {
                            Ok((listings, results, material, skipped, documents)) => {
                                tool.listings = listings;
                                tool.results = results;
                                let locale = language(cx);
                                let count = tool.results.len();
                                let matches = locale.count("library-match-count", count);
                                tool.message = format!("{matches}, {scope}");
                                if skipped > 0 {
                                    tool.message.push_str(&locale.message(
                                        "unreadable",
                                        &[("skipped", (skipped).to_string())],
                                    ));
                                }
                                match documents {
                                    Ok(documents) => tool.documents = documents,
                                    Err(error) => {
                                        tool.message.push_str(", ");
                                        tool.message.push_str(&locale.message(
                                            "could-not-search-documents",
                                            &[("error", error.to_string())],
                                        ));
                                    }
                                }
                                if reader.local_setup.semantic_enabled() {
                                    tool.related.waiting = Some(material);
                                }
                            }
                            Err(error) => {
                                tool.message = language(cx).message(
                                    "could-not-search-this-library",
                                    &[("error", (error).to_string())],
                                )
                            }
                        }
                    }
                    reader.resume_related_search(cx);
                    cx.notify();
                });
        })
        .detach();
    }

    pub(super) fn related_search_working(&self) -> bool {
        matches!(&self.tools, Some(LibraryTools::Search(tool)) if tool.related.progress.is_some() || tool.loading)
    }

    pub(super) fn resume_related_search(&mut self, cx: &mut Context<Self>) {
        let paused = self.settings_open
            || self.recording.visible
            || self.recording.busy_with_audio()
            || self.assistant.generating()
            || self.chat_working()
            || self.notebook_drafting();
        let scanning = self.local_setup.scanning() || self.local_setup.installing();
        let config = self.local_setup.semantic_configuration();
        let Some(LibraryTools::Search(tool)) = &mut self.tools else {
            return;
        };
        if scanning || tool.related.waiting.is_none() {
            return;
        }
        let Some(material) = tool.related.waiting.take() else {
            return;
        };
        if paused {
            tool.related.notice = Some(RelatedNotice::Paused);
            return;
        }
        let (Some(config), Some(cache_root)) = (
            config,
            preference_file().and_then(|path| Some(path.parent()?.join("semantic-search"))),
        ) else {
            tool.related.notice = Some(RelatedNotice::Setup);
            return;
        };
        if tool.related.worker.is_none() {
            match semantic_search::Worker::start() {
                Ok(worker) => tool.related.worker = Some(worker),
                Err(_) => {
                    tool.related.notice = Some(RelatedNotice::Failed);
                    return;
                }
            }
        }
        let Some(worker) = &tool.related.worker else {
            return;
        };
        let ticket = worker.submit(config, cache_root, material);
        tool.related.progress = Some(Arc::clone(&ticket.progress));
        let query_id = tool.query.entity_id();
        let generation = tool.generation;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(90))
                    .await;
                let result = ticket.result.try_recv();
                if !reader
                    .update(cx, |reader, cx| {
                        let Some(LibraryTools::Search(tool)) = &mut reader.tools else {
                            return false;
                        };
                        if tool.query.entity_id() != query_id
                            || tool.generation != generation
                            || !tool
                                .related
                                .progress
                                .as_ref()
                                .is_some_and(|progress| Arc::ptr_eq(progress, &ticket.progress))
                        {
                            return false;
                        }
                        let done = match result {
                            Ok(Ok(output)) => {
                                tool.related.output = Some(output);
                                true
                            }
                            Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                                tool.related.notice = Some(RelatedNotice::Failed);
                                true
                            }
                            Err(TryRecvError::Empty) => false,
                        };
                        if done {
                            tool.related.progress = None;
                        }
                        cx.notify();
                        !done
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn stop_related_search(&mut self, cx: &mut Context<Self>) {
        let Some(LibraryTools::Search(tool)) = &mut self.tools else {
            return;
        };
        tool.related.worker = None;
        let interrupted =
            tool.related.waiting.take().is_some() | tool.related.progress.take().is_some();
        if interrupted {
            tool.related.notice = Some(RelatedNotice::Paused);
            cx.notify();
        }
    }

    fn open_related_hit(&mut self, result_index: usize, hit_index: usize, cx: &mut Context<Self>) {
        let Some(LibraryTools::Search(tool)) = &self.tools else {
            return;
        };
        let Some(result) = tool
            .related
            .output
            .as_ref()
            .and_then(|output| output.results.get(result_index))
        else {
            return;
        };
        let Some(hit) = result.hits.get(hit_index).cloned() else {
            return;
        };
        self.open_tool_session(result.path.clone(), Some(hit), cx);
    }

    fn open_search_hit(
        &mut self,
        result_index: usize,
        flat_hit_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(LibraryTools::Search(tool)) = &self.tools else {
            return;
        };
        let Some(result) = tool.results.get(result_index) else {
            return;
        };
        let Some(hit) = result.hits.get(flat_hit_index).cloned() else {
            return;
        };
        let session_id = result.session.session_id.clone();
        let title = result.session.title.clone();
        let Some(listing) = tool
            .listings
            .iter()
            .find(|listing| session_id == listing.id)
        else {
            self.status = language(cx).message(
                "could-not-find-the-session-folder-for",
                &[("title", (title).to_string())],
            );
            cx.notify();
            return;
        };
        let path = listing.path.clone();
        self.open_tool_session(path, Some(hit), cx);
    }

    pub(super) fn open_tool_session(
        &mut self,
        path: PathBuf,
        hit: Option<SearchHit>,
        cx: &mut Context<Self>,
    ) {
        self.open_tool_session_at(path, hit, None, cx);
    }

    pub(super) fn open_tool_session_at(
        &mut self,
        path: PathBuf,
        hit: Option<SearchHit>,
        elapsed: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if self.loading {
            return;
        }
        self.stop_related_search(cx);
        self.loading = true;
        self.status = language(cx).text("opening-the-matching-notebook").into();
        cx.notify();
        let required_slide_hit = hit.as_ref().filter(|hit| hit.slide_id.is_some()).cloned();
        cx.spawn(async move |reader, cx| {
            let open_path = path.clone();
            let required_slide_hit = required_slide_hit.clone();
            let result = cx
                .background_spawn(async move {
                    let book = Notebook::open(&open_path)?;
                    if required_slide_hit
                        .as_ref()
                        .is_some_and(|hit| slide_hit_index(&book, hit).is_none())
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            "The matching slide was removed or changed.",
                        ));
                    }
                    Ok((open_path, book))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok((path, book)) => {
                        let target = hit
                            .as_ref()
                            .and_then(|hit| hit_row_index(&book, hit))
                            .or_else(|| {
                                let at = elapsed?;
                                book.transcript
                                    .iter()
                                    .position(|row| !row.marker && row.end_ms > at)
                                    .or_else(|| book.transcript.iter().rposition(|row| !row.marker))
                            });
                        let target_slide = hit.as_ref().and_then(|hit| slide_hit_index(&book, hit));
                        reader.assistant.close_view();
                        reader.show_notebook(book);
                        if let Some(target) = target {
                            reader.selected = target;
                            reader.list.scroll_to_reveal_item(target);
                        }
                        reader.notebook_tab = if target_slide.is_some() {
                            crate::workspace::NotebookTab::Presentations
                        } else if target.is_some() {
                            crate::workspace::NotebookTab::Transcript
                        } else {
                            crate::workspace::NotebookTab::Notes
                        };
                        reader.slide_index = target_slide;
                        reader.local_path = Some(path);
                        reader.local_library = None;
                        reader.library = None;
                        reader.snapshot = None;
                        reader.shared_revision = None;
                        reader.tools = None;
                    }
                    Err(error) => {
                        reader.status = language(cx).message(
                            "could-not-open-the-matching-notebook",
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

pub(super) fn session_label(
    session: &NotebookListing,
    locale: crate::appearance::Language,
) -> String {
    let mut label = session.title.clone();
    if let Some(date) = session
        .started_at_utc
        .as_deref()
        .and_then(|value| value.get(..10))
    {
        label.push_str(&format!(", {date}"));
    }
    if session.archived {
        label.push_str(locale.text("library-tools-value-3"));
    }
    label
}

fn timestamp(ms: u64) -> String {
    let seconds = ms / 1_000;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        (seconds / 60) % 60,
        seconds % 60
    )
}

pub(super) fn hit_row_index(book: &Notebook, hit: &SearchHit) -> Option<usize> {
    if hit.slide_id.is_some() {
        return None;
    }
    if let Some(id) = &hit.insertion_id {
        book.transcript
            .iter()
            .position(|row| row.insertion_id.as_ref() == Some(id))
    } else if hit.seq < 0 {
        book.transcript
            .iter()
            .position(|row| row.label.eq_ignore_ascii_case(&hit.speaker))
    } else {
        book.transcript
            .iter()
            .position(|row| row.seq == hit.seq as u64 && row.part_index == hit.part_index)
    }
}

pub(super) fn slide_hit_index(book: &Notebook, hit: &SearchHit) -> Option<usize> {
    let slide_id = hit.slide_id.as_ref()?;
    book.slides.iter().position(|slide| {
        slide.id == *slide_id
            && hit
                .slide_sha256
                .as_ref()
                .is_none_or(|expected| slide.sha256.eq_ignore_ascii_case(expected))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> Notebook {
        Notebook {
            id: "session".into(),
            title: "Interview".into(),
            active_version: "v1".into(),
            default_version: "v1".into(),
            versions: vec!["v1".into()],
            app: String::new(),
            language: String::new(),
            backend: String::new(),
            started_at_utc: None,
            utc_offset_minutes: 0,
            duration_ms: 0,
            archived: false,
            recovered: false,
            matter_ids: Vec::new(),
            participants: Vec::new(),
            notes: String::new(),
            notes_rich: None,
            transcript: vec![
                sonafolio_notebook::TranscriptRow {
                    seq: 4,
                    part_index: 0,
                    insertion_id: None,
                    speaker_participant_id: None,
                    cluster_key: None,
                    machine_cluster_key: None,
                    pinned: false,
                    original_text: None,
                    start_ms: 0,
                    end_ms: 100,
                    source: "Local".into(),
                    label: "Speaker 1".into(),
                    text: "first".into(),
                    timing_unavailable: false,
                    marker: false,
                    split: true,
                },
                sonafolio_notebook::TranscriptRow {
                    seq: 4,
                    part_index: 1,
                    insertion_id: None,
                    speaker_participant_id: None,
                    cluster_key: None,
                    machine_cluster_key: None,
                    pinned: false,
                    original_text: None,
                    start_ms: 100,
                    end_ms: 200,
                    source: "Local".into(),
                    label: "Speaker 1".into(),
                    text: "split".into(),
                    timing_unavailable: false,
                    marker: false,
                    split: true,
                },
                sonafolio_notebook::TranscriptRow {
                    seq: 0,
                    part_index: 0,
                    insertion_id: Some("human-line".into()),
                    speaker_participant_id: None,
                    cluster_key: None,
                    machine_cluster_key: None,
                    pinned: false,
                    original_text: None,
                    start_ms: 200,
                    end_ms: 200,
                    source: "System".into(),
                    label: "Speaker 2".into(),
                    text: "inserted".into(),
                    timing_unavailable: false,
                    marker: false,
                    split: false,
                },
            ],
            audio: Vec::new(),
            voice_ranges: Default::default(),
            speaker_hints: Vec::new(),
            meeting_cues: Default::default(),
            slides: Vec::new(),
        }
    }

    #[test]
    fn hit_navigation_uses_split_and_insertion_identity() {
        let book = book();
        let split = SearchHit {
            seq: 4,
            part_index: 1,
            insertion_id: None,
            start_ms: Some(100),
            speaker: "Speaker 1".into(),
            snippet: String::new(),
            matched_term: "split".into(),
            matches_original_only: false,
            is_speaker_name_match: false,
            slide_id: None,
            slide_sha256: None,
        };
        let inserted = SearchHit {
            seq: 0,
            part_index: 0,
            insertion_id: Some("human-line".into()),
            start_ms: Some(200),
            speaker: "Speaker 2".into(),
            snippet: String::new(),
            matched_term: "inserted".into(),
            matches_original_only: false,
            is_speaker_name_match: false,
            slide_id: None,
            slide_sha256: None,
        };
        assert_eq!(hit_row_index(&book, &split), Some(1));
        assert_eq!(hit_row_index(&book, &inserted), Some(2));
    }

    #[test]
    fn slide_search_hit_never_resolves_to_a_transcript_row() {
        let book = book();
        let hit = SearchHit {
            seq: -1,
            part_index: 0,
            insertion_id: None,
            start_ms: Some(100),
            speaker: String::new(),
            snippet: "Réunion".into(),
            matched_term: "réunion".into(),
            matches_original_only: false,
            is_speaker_name_match: false,
            slide_id: Some("slide-id".into()),
            slide_sha256: Some("a".repeat(64)),
        };
        assert_eq!(hit_row_index(&book, &hit), None);

        let mut book = book;
        book.slides = vec![sonafolio_notebook::Slide {
            id: "slide-id".into(),
            path: PathBuf::from("slide.jpg"),
            sha256: "a".repeat(64),
            elapsed_ms: 100,
            provider: "ocr".into(),
            pinned: false,
            ocr_text: Some("Réunion".into()),
        }];
        assert_eq!(slide_hit_index(&book, &hit), Some(0));
        let mut stale = hit;
        stale.slide_sha256 = Some("b".repeat(64));
        assert_eq!(slide_hit_index(&book, &stale), None);
    }
}
