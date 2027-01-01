use super::{
    Reader,
    assistant_queue::JobHandle,
    button,
    diagnostics::SummaryActivity,
    notebook_actions::TextDraft,
    preferences::Preferences,
    runtime_setup::{AssistantTask, LocalSetup},
};
use crate::appearance::{Language as UiLanguage, language};
use gpui::{ClipboardItem, Context, Role, div, prelude::*};
use sonafolio_assistant::{
    SummaryError, SummaryGenerator, SummaryPhase, SummaryProgress, SummaryRequest, SummaryStore,
    SummaryVersion, TranscriptLine,
};
use sonafolio_notebook::Notebook;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

pub(super) struct AssistantPanel {
    pub enabled: bool,
    history_expanded: bool,
    history: Vec<crate::knowledge::Evidence>,
    source: Option<SummarySource>,
    language: Option<sonafolio_languages::Language>,
    summaries: Vec<SummaryVersion>,
    selected: usize,
    job: Option<Job>,
    review: Option<Review>,
    correction: Option<crate::spelling::QuickCorrection>,
    generate_on_open: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SummaryOrigin {
    Transcript,
    Recordings,
    Collection,
}

impl SummaryOrigin {
    fn back_label(self, locale: UiLanguage) -> &'static str {
        match self {
            Self::Transcript => locale.text("back-to-transcript"),
            Self::Recordings => locale.text("back-to-recordings"),
            Self::Collection => locale.text("back-to-collection"),
        }
    }
}

#[derive(Clone)]
struct SummarySource {
    matter_ids: Vec<String>,
    path: PathBuf,
    origin: SummaryOrigin,
    writable: bool,
    id: String,
    title: String,
    version: String,
    language: String,
    started: Option<String>,
    transcript: Arc<[TranscriptLine]>,
}

impl SummarySource {
    fn new(path: PathBuf, book: &Notebook, origin: SummaryOrigin, writable: bool) -> Self {
        Self {
            path,
            origin,
            writable,
            id: book.id.clone(),
            title: book.title.clone(),
            version: book.active_version.clone(),
            language: book.language.clone(),
            matter_ids: book.matter_ids.clone(),
            started: book.started_at_utc.clone(),
            transcript: book
                .transcript
                .iter()
                .map(|row| TranscriptLine {
                    at_ms: row.start_ms,
                    speaker: row.label.clone(),
                    text: row.text.clone(),
                    marker: row.marker,
                })
                .collect(),
        }
    }
}

struct Job {
    handle: JobHandle,
    progress: Arc<Mutex<Generation>>,
}

struct Generation {
    phase: String,
    preview: String,
}

enum SummaryOutcome {
    Saved(Box<SummaryVersion>),
    Existing(Vec<SummaryVersion>),
}

struct Review {
    source: String,
    draft: Arc<TextDraft>,
}

impl AssistantPanel {
    pub fn from_preferences(preferences: &Preferences) -> Self {
        Self {
            enabled: preferences.assistant_enabled.unwrap_or(true),
            history_expanded: false,
            history: vec![],
            source: None,
            language: preferences
                .summary_language
                .as_deref()
                .and_then(sonafolio_languages::Language::from_code_or_name),
            summaries: Vec::new(),
            selected: 0,
            job: None,
            review: None,
            correction: None,
            generate_on_open: false,
        }
    }

    pub fn save_to(&self, preferences: &mut Preferences) {
        preferences.assistant_enabled = Some(self.enabled);
        preferences.summary_language = self.language.map(|language| match language.code {
            "en" | "fr" => language.name.to_owned(),
            code => code.to_owned(),
        });
    }

    pub fn generating(&self) -> bool {
        self.job.is_some()
    }

    pub fn visible(&self) -> bool {
        self.source.is_some()
    }

    pub fn reviewing(&self) -> bool {
        self.review.is_some()
    }

    pub fn close_view(&mut self) {
        self.correction = None;
        self.history.clear();
        self.source = None;
        self.job = None;
        self.review = None;
        self.generate_on_open = false;
        self.summaries.clear();
        self.selected = 0;
    }

    pub fn requested_language(&self) -> Option<&'static str> {
        self.language.map(|language| language.name)
    }

    pub(super) fn language_picker(
        &self,
        id: &'static str,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let choices =
            std::iter::once((None, locale.text("follow-transcript-language").into(), true))
                .chain(
                    crate::controls::meeting_languages()
                        .into_iter()
                        .map(|(language, label)| (Some(language), label, true)),
                )
                .collect();
        crate::controls::select(
            id,
            locale.text("output-language"),
            Some(self.language),
            choices,
            None,
            |reader, choice, cx| {
                reader.assistant.language = choice;
                reader.save_preferences();
                cx.notify();
            },
            cx,
        )
        .searchable()
    }

    pub fn render(
        &self,
        setup: &LocalSetup,
        drive: &crate::drive::Drive,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let mut panel = div()
            .id("summary-panel")
            .flex()
            .flex_col()
            .min_h_0()
            .flex_1()
            .gap_3()
            .overflow_y_scroll()
            .child(
                div()
                    .id("summary-title")
                    .role(Role::Heading)
                    .aria_level(2)
                    .map(crate::typography::page)
                    .child(language(cx).text("meeting-summary")),
            );
        let Some(source) = &self.source else {
            return panel;
        };
        let writable = source.writable;
        if source.origin != SummaryOrigin::Transcript {
            panel = panel.child(
                div()
                    .id("summary-notebook")
                    .role(Role::Heading)
                    .aria_level(3)
                    .map(crate::typography::group)
                    .aria_label(source.title.clone())
                    .child(source.title.clone()),
            );
        }
        if self.reviewing() {
            let locale = language(cx);
            return panel
                .child(locale.text("save-the-changes-in-your-text-editor"))
                .child(
                    crate::controls::action_row()
                        .child(button(
                            "summary-review-save",
                            locale.text("save-reviewed-revision").into(),
                            |r, c| r.save_summary_review(false, c),
                            cx,
                        ))
                        .child(crate::spelling::save_and_remember(
                            "summary-remember",
                            |r, c| r.save_summary_review(true, c),
                            cx,
                        ))
                        .child(button(
                            "summary-review-editor",
                            locale.text("open-text-editor").into(),
                            Reader::open_summary_editor,
                            cx,
                        ))
                        .child(button(
                            "summary-review-cancel",
                            locale.text("cancel-review").into(),
                            Reader::cancel_summary_review,
                            cx,
                        )),
                );
        }
        let mut actions = crate::controls::action_row();
        let mut preview = None;
        if let Some(job) = &self.job {
            let progress = job
                .progress
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            preview = Some(progress.preview.clone());
            let phase = if job.handle.is_cancelled() {
                language(cx).text("cancelling-summary")
            } else {
                &progress.phase
            };
            panel = panel.child(
                div()
                    .id("summary-progress")
                    .role(Role::Status)
                    .aria_label(phase.to_owned())
                    .child(phase.to_owned()),
            );
            actions = actions.child(button(
                "summary-cancel",
                language(cx).text("cancel-summary").into(),
                Reader::cancel_summary,
                cx,
            ));
        } else {
            actions = actions.child(crate::back_button(
                "summary-back",
                source.origin.back_label(language(cx)).into(),
                Reader::hide_summary,
                cx,
            ));
            if source.origin != SummaryOrigin::Transcript {
                actions = actions.child(button(
                    "summary-open-transcript",
                    language(cx).text("open-transcript").into(),
                    Reader::open_summary_transcript,
                    cx,
                ));
            }
            if writable && self.enabled {
                actions = actions
                    .child(self.language_picker("summary-language", cx))
                    .when(setup.ready() && !setup.installing(), |actions| {
                        actions.child(button(
                            "summary-generate",
                            language(cx).text("generate-summary").into(),
                            Reader::generate_summary,
                            cx,
                        ))
                    });
            }
        }
        panel = panel.child(actions);
        if writable
            && let Some(root) = sonafolio_notebook::vocabulary::session_library(&source.path)
        {
            panel = panel.child(drive.panel(
                crate::drive::key(root, "session", &source.id),
                true,
                !self.summaries.is_empty() && !self.generating(),
                cx,
            ));
        }
        if self.enabled && !self.history.is_empty() {
            let label = language(cx).text(if self.history_expanded {
                "history-close"
            } else {
                "related-history"
            });
            panel = panel.child(crate::controls::action_row().child(button(
                "history-expand",
                format!("{label} ({})", self.history.len()),
                |r, c| {
                    r.assistant.history_expanded = !r.assistant.history_expanded;
                    c.notify()
                },
                cx,
            )));
            if self.history_expanded {
                panel = panel.child(crate::knowledge::panel(
                    &self.history,
                    drive,
                    writable && !self.summaries.is_empty() && !self.generating(),
                    cx,
                ));
            }
        }
        if writable {
            if !self.enabled {
                panel = panel.child(disabled_notice(cx));
            } else if !self.generating() {
                panel =
                    panel.child(setup.render_assistant(AssistantTask::Summary, false, false, cx));
            }
        }
        if let Some(preview) = preview {
            if !preview.is_empty() {
                let label = language(cx).text("summary-draft");
                panel = panel.child(
                    div()
                        .id("summary-stream")
                        .role(Role::Document)
                        .aria_label(label)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_sm().child(label))
                        .child(render_markdown(&preview)),
                );
            }
            return panel;
        }
        if self.summaries.is_empty() {
            return panel.child(div().child(language(cx).text("no-saved-summaries-yet")));
        }
        let mut versions = div().flex().flex_wrap().gap_2();
        for (index, summary) in self.summaries.iter().enumerate().rev() {
            let date = summary.created_at.get(..10).unwrap_or(&summary.created_at);
            versions = versions.child(button(
                ("summary-version", index),
                format!(
                    "{}, {date}, {}",
                    summary.id, summary.source_transcript_version
                ),
                move |reader, cx| {
                    if reader.assistant.selected != index {
                        reader.assistant.correction = None;
                        reader.assistant.selected = index;
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        versions = versions.child(button(
            "summary-copy",
            language(cx).text("copy-summary").into(),
            Reader::copy_summary,
            cx,
        ));
        if writable && let Some(summary) = self.summaries.get(self.selected) {
            let title = format!("{}, {}", source.title, language(cx).text("meeting-summary"));
            let text = summary.content_markdown.clone();
            versions = versions.child(button(
                "summary-doc",
                language(cx).text("drive-create").into(),
                move |r, c| r.create_doc(title.clone(), text.clone(), c),
                cx,
            ));
            versions = versions
                .child(button(
                    "summary-correct",
                    language(cx).text("quick-correct").into(),
                    |r, c| {
                        r.assistant.correction = Some(crate::spelling::QuickCorrection::new(c));
                        c.notify();
                    },
                    cx,
                ))
                .child(button(
                    "summary-review",
                    language(cx).text("review-summary").into(),
                    Reader::review_summary,
                    cx,
                ));
        }
        panel = panel.child(versions);
        if let Some(correction) = &self.correction {
            panel = panel.child(correction.render(
                Reader::correct_summary,
                |r, c| {
                    r.assistant.correction = None;
                    c.notify();
                },
                cx,
            ));
        }
        if let Some(version) = self.summaries.get(self.selected) {
            if let Some(source) = &version.revised_from {
                let label = language(cx)
                    .message("reviewed-revision-of", &[("source", (source).to_string())]);
                panel = panel.child(
                    div()
                        .id("summary-review-source")
                        .role(Role::Status)
                        .aria_label(label.clone())
                        .child(label),
                );
            }
            let locale = language(cx);
            let notice = if version.stale {
                Some(
                    locale
                        .text("the-source-transcript-was-edited-after-this")
                        .to_owned(),
                )
            } else if version.source_transcript_version != source.version {
                Some(locale.message(
                    "this-summary-uses-transcript",
                    &[("value1", (version.source_transcript_version).to_string())],
                ))
            } else {
                None
            };
            if let Some(notice) = notice {
                panel = panel.child(
                    div()
                        .id("summary-source-notice")
                        .role(Role::Status)
                        .aria_label(notice.clone())
                        .child(notice),
                );
            }
            panel = panel.child(render_markdown(&version.content_markdown));
        }
        panel
    }
}

pub(super) fn render_markdown(markdown: &str) -> impl IntoElement {
    let mut content = div().flex().flex_col().gap_1();
    for line in markdown.lines() {
        let heading = line.trim_start_matches('#');
        if heading.len() != line.len() && heading.starts_with(' ') {
            content = content.child(
                div()
                    .mt_2()
                    .map(crate::typography::section)
                    .child(heading.trim().to_owned()),
            );
        } else if let Some(item) = line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")) {
            content = content.child(div().pl_3().child(format!("• {item}")));
        } else if !line.trim().is_empty() {
            content = content.child(div().child(line.to_owned()));
        }
    }
    content
}

pub(super) fn summary_phase(phase: SummaryPhase, locale: UiLanguage) -> &'static str {
    match phase {
        SummaryPhase::ReadingTranscript => locale.text("reading-the-transcript"),
        SummaryPhase::CombiningNotes => locale.text("combining-notes"),
        SummaryPhase::Generating => locale.text("generating-summary"),
        SummaryPhase::SwitchingEngine => switching_engine(locale),
        SummaryPhase::Retrying => locale.text("trying-a-shorter-summary"),
    }
}

pub(super) fn switching_engine(locale: UiLanguage) -> &'static str {
    locale.text("starting-another-local-engine")
}

pub(super) fn interrupted_for_recording(locale: UiLanguage) -> &'static str {
    locale.text("the-assistant-stopped-so-recording-could-start")
}

pub(super) fn assistant_error(error: &SummaryError, locale: UiLanguage) -> String {
    match error {
        SummaryError::Cancelled => locale.text("assistant-error-cancelled").into(),
        SummaryError::Deadline => locale.text("assistant-error-deadline").into(),
        SummaryError::Invalid(message)
        | SummaryError::Startup(message)
        | SummaryError::Generation(message) => match message.as_str() {
            "Enter a question that fits the assistant's context." => locale
                .text("assistant-error-enter-a-question-that-fits-the-assistant")
                .into(),
            "The local model took too long to respond." => locale
                .text("assistant-error-the-local-model-took-too-long-to")
                .into(),
            "The local model server could not accept a connection." => locale
                .text("assistant-error-the-local-model-server-could-not-accept")
                .into(),
            "Choose a local assistant engine and model first." => locale
                .text("assistant-error-choose-a-local-assistant-engine-and-model")
                .into(),
            "The selected assistant model does not match the catalog download." => locale
                .text("assistant-error-the-selected-assistant-model-does-not-match")
                .into(),
            "The selected model file changed after it was verified. Recheck the model before generating a summary." => {
                locale
                    .text("assistant-error-the-selected-model-file-changed-after-it")
                    .into()
            }
            "This conversation has been moved or removed." => locale
                .text("assistant-error-this-conversation-has-been-moved-or-removed")
                .into(),
            "Restore this conversation before asking a question." => locale
                .text("assistant-error-restore-this-conversation-before-asking-a-question")
                .into(),
            "There is no transcript text available for this question." => locale
                .text("assistant-error-there-is-no-transcript-text-available-for")
                .into(),
            "The local model could not finish the answer. The conversation was kept as it was." => {
                locale
                    .text("assistant-error-the-local-model-could-not-finish-the")
                    .into()
            }
            "The model could not finish this summary. No revision was saved. Try another summary model." => {
                locale
                    .text("assistant-error-the-model-could-not-finish-this-summary")
                    .into()
            }
            "Enter a nonempty summary of at most 512 KiB." => locale
                .text("assistant-error-enter-a-nonempty-summary-of-at-most")
                .into(),
            "The original summary changed. Open it again to review." => locale
                .text("assistant-error-the-original-summary-changed-open-it-again")
                .into(),
            "The model could not finish this draft. No revision was saved." => locale
                .text("assistant-error-the-model-could-not-finish-this-draft")
                .into(),
            "The local model could not finish a recap with complete source coverage and valid timestamps. No revision was saved." => locale
                .text("assistant-error-the-local-model-could-not-finish-a-recap-with-complete-source-coverage")
                .into(),
            "The local model context is too small for complete recap notes." => locale
                .text("assistant-error-the-local-model-context-is-too-small-for-complete-recap-notes")
                .into(),
            "The complete transcript notes exceed this local model's context limit. Choose a model with a larger context window." => locale
                .text("assistant-error-the-complete-transcript-notes-exceed-this-model-context")
                .into(),
            "Add notes or record speech before drafting a recap." => locale
                .text("assistant-error-add-notes-or-record-speech-before-drafting")
                .into(),
            "This transcript is too long to summarize within the model's context limit." => locale
                .text("assistant-error-this-transcript-is-too-long-to-summarize")
                .into(),
            _ => message.clone(),
        },
        SummaryError::Io(error) => error.to_string(),
    }
}

pub(super) fn disabled_message(locale: UiLanguage) -> &'static str {
    locale.text("the-assistant-is-off")
}

pub(super) fn disabled_notice(cx: &mut Context<Reader>) -> impl IntoElement {
    let locale = language(cx);
    let message = disabled_message(locale);
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            div()
                .id("assistant-disabled")
                .role(Role::Status)
                .aria_label(message)
                .child(message),
        )
        .child(button(
            "assistant-settings-when-disabled",
            locale.text("open-settings").into(),
            Reader::show_settings,
            cx,
        ))
}

impl Reader {
    pub(super) fn local_assistant(
        &self,
        task: AssistantTask,
        locale: UiLanguage,
    ) -> Result<super::runtime_setup::AssistantEngine, &'static str> {
        self.check_assistant(locale)?;
        self.local_setup
            .full_assistant(task)
            .ok_or_else(|| locale.text("set-up-the-local-assistant-first"))
    }

    pub(super) fn check_assistant(&self, locale: UiLanguage) -> Result<(), &'static str> {
        if !self.assistant.enabled {
            return Err(disabled_message(locale));
        }
        if self.assistant_testing() {
            return Err(locale.text("wait-for-the-local-model-test-to"));
        }
        Ok(())
    }

    pub(super) fn toggle_assistant(&mut self, cx: &mut Context<Self>) {
        let enabled = self.assistant.enabled;
        self.assistant.enabled = !enabled;
        self.status.clear();
        if let Err(error) = self.try_save_preferences() {
            self.assistant.enabled = enabled;
            self.status = language(cx).message(
                "could-not-save-your-app-settings",
                &[("error", (error).to_string())],
            );
        } else if enabled {
            self.cancel_summary(cx);
            self.stop_answer(cx);
            self.cancel_notebook_recap(cx);
            self.cancel_generation_model_test(cx);
        }
        cx.notify();
    }

    fn find_history(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self
            .assistant
            .source
            .clone()
            .filter(|s| s.writable && self.assistant.enabled)
        else {
            return;
        };
        let Some(root) = self.local_recordings_path() else {
            return;
        };
        if sonafolio_notebook::vocabulary::session_library(&source.path) != Some(root.as_path()) {
            return;
        }
        let Some(before) = source
            .started
            .as_deref()
            .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
        else {
            return;
        };
        let semantic = self.local_setup.semantic_configuration();
        let identity = source.transcript.clone();
        cx.spawn(async move |reader, cx| {
            let hits = cx
                .background_spawn(async move {
                    if !sonafolio_library_index::indexing_enabled(&root).unwrap_or(false) {
                        return vec![];
                    }
                    crate::knowledge::Search {
                        root: &root,
                        before: before.timestamp(),
                        exclude: &source.id,
                        semantic: semantic.as_ref(),
                        cancel: &std::sync::atomic::AtomicBool::new(false),
                    }
                    .find(
                        Notebook::discover(&root).unwrap_or_default(),
                        &source.title,
                        "",
                        &source.transcript,
                    )
                })
                .await;
            _ = reader.update(cx, |r, c| {
                if r.assistant
                    .source
                    .as_ref()
                    .is_some_and(|s| Arc::ptr_eq(&s.transcript, &identity))
                {
                    r.assistant.history_expanded = hits.iter().any(|e| e.needs_review());
                    r.assistant.history = hits;
                    c.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn dismiss_history(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.assistant.history.len() {
            self.assistant.history.remove(i);
            cx.notify()
        }
    }

    pub(super) fn append_reference(&mut self, quote: &str, cx: &mut Context<Self>) {
        if self.loading || self.assistant.generating() || self.assistant.reviewing() {
            return;
        }
        let Some(source) = self.assistant.source.as_ref().filter(|s| s.writable) else {
            return;
        };
        let Some(version) = self.assistant.summaries.get(self.assistant.selected) else {
            return;
        };
        if version.content_markdown.contains(quote) {
            return;
        }
        let path = source.path.clone();
        let original = version.content_markdown.clone();
        let id = version.id.clone();
        let edited = format!("{original}\n\n{quote}");
        self.loading = true;
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    SummaryStore::save_review(&path, &id, &original, &edited)
                })
                .await;
            _ = reader.update(cx, |r, c| {
                r.loading = false;
                match result {
                    Ok(versions) => {
                        r.assistant.selected = versions.len().saturating_sub(1);
                        r.assistant.summaries = versions;
                        r.status = language(c).text("reviewed-revision-saved").into();
                    }
                    Err(e) => r.status = assistant_error(&e, language(c)),
                }
                c.notify();
            });
        })
        .detach();
    }

    fn copy_summary(&mut self, cx: &mut Context<Self>) {
        let Some(summary) = self.assistant.summaries.get(self.assistant.selected) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(summary.content_markdown.clone()));
        self.status = language(cx).text("summary-copied").into();
        cx.notify();
    }

    pub(super) fn show_summary(&mut self, cx: &mut Context<Self>) {
        let Some(book) = &self.notebook else { return };
        let writable = self.local_path.is_some();
        let path = self.local_path.clone().or_else(|| {
            self.snapshot
                .as_ref()
                .map(|directory| directory.path().join("notebook"))
        });
        if let Some(path) = path {
            let source = SummarySource::new(path, book, SummaryOrigin::Transcript, writable);
            self.open_summary_source(move || Ok(source), false, cx);
        }
    }

    pub(super) fn open_listing_summary(
        &mut self,
        path: PathBuf,
        origin: SummaryOrigin,
        generate: bool,
        cx: &mut Context<Self>,
    ) {
        self.open_summary_source(
            move || {
                let book = Notebook::open(&path)?;
                Ok(SummarySource::new(path, &book, origin, true))
            },
            generate,
            cx,
        );
    }

    fn open_summary_source(
        &mut self,
        load: impl FnOnce() -> Result<SummarySource, SummaryError> + Send + 'static,
        generate: bool,
        cx: &mut Context<Self>,
    ) {
        if self.loading
            || self.editing_notebook()
            || self.editing_collection()
            || self.assistant.generating()
        {
            return;
        }
        self.loading = true;
        self.playback = None;
        self.stop_related_search(cx);
        self.refresh_local_setup(cx);
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let source = load()?;
                    let summaries = SummaryStore::load(&source.path)?;
                    Ok::<_, SummaryError>((source, summaries))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok((source, summaries)) => {
                        reader.assistant.generate_on_open =
                            generate && source.writable && summaries.is_empty();
                        reader.assistant.selected = summaries.len().saturating_sub(1);
                        reader.assistant.summaries = summaries;
                        reader.assistant.history.clear();
                        reader.assistant.history_expanded = false;
                        reader.assistant.source = Some(source);
                        reader.find_history(cx);
                        reader.start_pending_summary(cx);
                    }
                    Err(error) => {
                        reader.status = language(cx).message(
                            "could-not-open-the-summaries",
                            &[("error", (error).to_string())],
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn start_pending_summary(&mut self, cx: &mut Context<Self>) {
        if self.assistant.generate_on_open && !self.local_setup.scanning() {
            self.run_summary(true, None, cx);
        }
    }

    fn hide_summary(&mut self, cx: &mut Context<Self>) {
        if !self.loading
            && !self.assistant.generating()
            && !self.assistant.reviewing()
            && !self.local_setup.installing()
        {
            self.assistant.close_view();
            self.status.clear();
            self.refresh_listing_summaries(cx);
            cx.notify();
        }
    }

    fn open_summary_transcript(&mut self, cx: &mut Context<Self>) {
        if !self.assistant.generating()
            && !self.assistant.reviewing()
            && let Some(source) = &self.assistant.source
            && source.origin != SummaryOrigin::Transcript
        {
            self.open_tool_session(source.path.clone(), None, cx);
        }
    }

    fn review_summary(&mut self, cx: &mut Context<Self>) {
        if self.loading
            || self
                .assistant
                .source
                .as_ref()
                .is_none_or(|source| !source.writable)
            || self.editing_notebook()
            || self.assistant.generating()
        {
            return;
        }
        let Some(summary) = self.assistant.summaries.get(self.assistant.selected) else {
            return;
        };
        match TextDraft::new("meeting-summary.txt", &summary.content_markdown, None) {
            Ok(draft) => {
                self.assistant.correction = None;
                self.assistant.review = Some(Review {
                    source: summary.id.clone(),
                    draft: Arc::new(draft),
                });
                self.status.clear();
                self.open_summary_editor(cx);
            }
            Err(error) => {
                self.status = language(cx).message(
                    "could-not-open-the-summary-for-review",
                    &[("error", (error).to_string())],
                );
            }
        }
        cx.notify();
    }

    fn open_summary_editor(&mut self, cx: &mut Context<Self>) {
        if !self.loading
            && let Some(review) = &self.assistant.review
        {
            cx.open_with_system(&review.draft.file);
        }
    }

    fn cancel_summary_review(&mut self, cx: &mut Context<Self>) {
        if !self.loading {
            self.assistant.review = None;
            self.status.clear();
            cx.notify();
        }
    }

    fn correct_summary(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.assistant.generating() {
            return;
        }
        let (Some(source), Some(summary), Some(form)) = (
            &self.assistant.source,
            self.assistant.summaries.get(self.assistant.selected),
            &self.assistant.correction,
        ) else {
            return;
        };
        if !source.writable {
            return;
        }
        let locale = language(cx);
        let (request, rule) = match form.rule(cx) {
            Ok(pair) => pair,
            Err(message) => {
                self.status = message;
                cx.notify();
                return;
            }
        };
        let edited = rule.apply(&summary.content_markdown);
        if edited == summary.content_markdown {
            self.status = locale.text("quick-no-match").into();
            cx.notify();
            return;
        }
        let edited = edited.into_owned();
        let original = summary.content_markdown.clone();
        let path = source.path.clone();
        let id = summary.id.clone();
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let versions = SummaryStore::save_review(&path, &id, &original, &edited)?;
                    let learned = crate::spelling::remember_request(&request, locale)
                        .unwrap_or_else(|e| {
                            locale.message("quick-error", &[("error", e.to_string())])
                        });
                    Ok::<_, SummaryError>((versions, learned))
                })
                .await;
            _ = reader.update(cx, |r, c| {
                r.loading = false;
                match result {
                    Ok((versions, message)) => {
                        r.assistant.correction = None;
                        r.assistant.selected = versions.len().saturating_sub(1);
                        r.assistant.summaries = versions;
                        r.status = format!("{} {message}", locale.text("reviewed-revision-saved"));
                        r.refresh_vocabulary_projection(c);
                    }
                    Err(e) => r.status = assistant_error(&e, locale),
                }
                c.notify();
            });
        })
        .detach();
    }

    fn save_summary_review(&mut self, remember: bool, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let (Some(review), Some(source)) = (&self.assistant.review, &self.assistant.source) else {
            return;
        };
        let path = source.path.clone();
        let draft = Arc::clone(&review.draft);
        let source = review.source.clone();
        let locale = language(cx);
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let edited = draft
                        .read(SummaryStore::MAX_REVIEW_BYTES)
                        .map_err(|error| {
                            if error.kind() == std::io::ErrorKind::FileTooLarge {
                                SummaryError::Invalid(
                                    "Enter a nonempty summary of at most 512 KiB.".into(),
                                )
                            } else {
                                SummaryError::from(error)
                            }
                        })?;
                    let saved =
                        SummaryStore::save_review(&path, &source, &draft.original, &edited)?;
                    let outcome = remember
                        .then(|| crate::spelling::remember_edit(&draft.original, &edited, locale));
                    Ok::<_, SummaryError>((saved, outcome))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                let locale = language(cx);
                match result {
                    Ok((summaries, outcome)) => {
                        reader.assistant.selected = summaries.len().saturating_sub(1);
                        reader.assistant.summaries = summaries;
                        reader.assistant.review = None;
                        reader.status = locale.text("reviewed-revision-saved").into();
                        if let Some(message) = outcome {
                            reader.status.push(' ');
                            reader.status.push_str(&message);
                            reader.refresh_vocabulary_projection(cx);
                        }
                    }
                    Err(error) => {
                        reader.note_summary_error(&error);
                        reader.status = assistant_error(&error, locale);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_summary(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.assistant.job {
            job.handle.cancel();
            cx.notify();
        }
    }

    fn generate_summary(&mut self, cx: &mut Context<Self>) {
        self.run_summary(false, None, cx);
    }

    pub(super) fn run_summary(
        &mut self,
        only_if_missing: bool,
        reference: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.assistant.generate_on_open = false;
        if self.loading
            || self.assistant.generating()
            || self.assistant.reviewing()
            || self.local_setup.installing()
        {
            return;
        }
        let Some(source) = self
            .assistant
            .source
            .as_ref()
            .filter(|source| source.writable)
            .cloned()
        else {
            return;
        };
        let assistant = match self.local_assistant(AssistantTask::Summary, language(cx)) {
            Ok(assistant) => assistant,
            Err(message) => {
                self.status = message.into();
                cx.notify();
                return;
            }
        };
        let requested_language = self.assistant.requested_language();
        let (handle, ticket) = self.assistant_queue.request();
        let flag = handle.flag();
        let locale = language(cx);
        let starting = locale.text("checking-the-selected-model");
        let progress = Arc::new(Mutex::new(Generation {
            phase: starting.into(),
            preview: String::new(),
        }));
        self.assistant.job = Some(Job {
            handle,
            progress: Arc::clone(&progress),
        });
        let journal = self.diagnostics.journal();
        if let Some(journal) = &journal {
            journal.summary(SummaryActivity::Queued);
        }
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let waiting_status = Arc::clone(&progress);
            let generation_journal = journal.clone();
            let result = ticket
                .run(
                    &reader,
                    cx,
                    move |waiting| {
                        waiting_status
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .phase = waiting
                            .map_or(starting, |reason| reason.label(locale))
                            .into();
                    },
                    move |cancelled| {
                        if only_if_missing {
                            let summaries = SummaryStore::load(&source.path)?;
                            if !summaries.is_empty() {
                                return Ok(SummaryOutcome::Existing(summaries));
                            }
                        }
                        let model_name = assistant
                            .model
                            .file_name()
                            .and_then(|part| part.to_str())
                            .unwrap_or_default();
                        let source_language =
                            (!source.language.is_empty()).then_some(source.language.as_str());
                        SummaryGenerator::generate_with_reference(
                            SummaryRequest {
                                matter_ids: &source.matter_ids,
                                session_id: &source.id,
                                session_dir: &source.path,
                                transcript_version: &source.version,
                                transcript: &source.transcript,
                                source_language,
                                requested_language,
                                model_name,
                                model_path: &assistant.model,
                                model_sha256: assistant.sha256.unwrap_or_default(),
                                model_context: assistant.context,
                            },
                            &assistant.runtime,
                            cancelled,
                            reference.as_deref(),
                            |event| {
                                let mut state =
                                    progress.lock().unwrap_or_else(|error| error.into_inner());
                                match event {
                                    SummaryProgress::Phase(phase) => {
                                        if let Some(journal) = &generation_journal {
                                            journal.summary(phase.into());
                                        }
                                        state.phase = summary_phase(phase, locale).into();
                                    }
                                    SummaryProgress::Preview(text) => {
                                        state.preview = text.to_owned();
                                    }
                                }
                            },
                        )
                        .map(Box::new)
                        .map(SummaryOutcome::Saved)
                    },
                )
                .await;
            if let Some(journal) = &journal {
                journal.summary(match &result {
                    Ok(SummaryOutcome::Saved(_)) => SummaryActivity::Saved,
                    Ok(SummaryOutcome::Existing(_)) => SummaryActivity::AlreadySaved,
                    Err(SummaryError::Cancelled) => SummaryActivity::Cancelled,
                    Err(_) => SummaryActivity::Failed,
                });
            }
            _ = reader.update(cx, |reader, cx| {
                reader.continue_speaker_detection(cx);
                let Some(job) = &reader.assistant.job else {
                    return;
                };
                if !job.handle.matches(&flag) {
                    return;
                }
                let was_interrupted = job.handle.interrupted_by_recording();
                reader.assistant.job = None;
                match result {
                    Ok(SummaryOutcome::Saved(summary)) => {
                        reader.assistant.selected = reader.assistant.summaries.len();
                        reader.assistant.summaries.push(*summary);
                        reader.status = language(cx).text("summary-saved").into();
                    }
                    Ok(SummaryOutcome::Existing(summaries)) => {
                        reader.assistant.selected = summaries.len().saturating_sub(1);
                        reader.assistant.summaries = summaries;
                        reader.status = locale.text("summary-is-already-saved").into();
                    }
                    Err(SummaryError::Cancelled) if was_interrupted => {
                        reader.status = interrupted_for_recording(locale).into();
                    }
                    Err(error) => {
                        reader.note_summary_error(&error);
                        reader.status = assistant_error(&error, locale);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                if !reader
                    .update(cx, |reader, cx| {
                        if !reader.assistant.generating() {
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }
}
