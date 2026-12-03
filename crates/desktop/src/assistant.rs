use super::{
    Reader,
    assistant_queue::JobHandle,
    button,
    diagnostics::SummaryActivity,
    notebook_actions::TextDraft,
    preferences::Preferences,
    remote_inference,
    runtime_setup::{AssistantTask, LocalSetup},
};
use crate::appearance::{Language as UiLanguage, language};
use gpui::{ClipboardItem, Context, FontWeight, Role, div, prelude::*};
use localscribe_assistant::{
    SummaryError, SummaryGenerator, SummaryPhase, SummaryProgress, SummaryRequest, SummaryStore,
    SummaryVersion, TranscriptLine, calibration,
};
use localscribe_notebook::Notebook;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

pub(super) struct AssistantPanel {
    pub enabled: bool,
    source: Option<SummarySource>,
    language: Language,
    summaries: Vec<SummaryVersion>,
    selected: usize,
    job: Option<Job>,
    review: Option<Review>,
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
            Self::Transcript => locale.pick("Back to transcript", "Retour à la transcription"),
            Self::Recordings => locale.pick("Back to recordings", "Retour aux enregistrements"),
            Self::Collection => locale.pick("Back to collection", "Retour à la collection"),
        }
    }
}

#[derive(Clone)]
struct SummarySource {
    path: PathBuf,
    origin: SummaryOrigin,
    writable: bool,
    id: String,
    title: String,
    version: String,
    language: String,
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

#[derive(Clone, Copy)]
enum Language {
    Transcript,
    English,
    French,
}

impl Language {
    fn choice(self) -> Option<&'static str> {
        match self {
            Self::Transcript => None,
            Self::English => Some("English"),
            Self::French => Some("French"),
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
            source: None,
            language: match preferences.summary_language.as_deref() {
                Some("English") => Language::English,
                Some("French") => Language::French,
                _ => Language::Transcript,
            },
            summaries: Vec::new(),
            selected: 0,
            job: None,
            review: None,
            generate_on_open: false,
        }
    }

    pub fn save_to(&self, preferences: &mut Preferences) {
        preferences.assistant_enabled = Some(self.enabled);
        preferences.summary_language = self.language.choice().map(str::to_owned);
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
        self.source = None;
        self.job = None;
        self.review = None;
        self.generate_on_open = false;
        self.summaries.clear();
        self.selected = 0;
    }

    pub fn requested_language(&self) -> Option<&'static str> {
        self.language.choice()
    }

    pub fn language_label(&self, locale: UiLanguage) -> &'static str {
        match self.language {
            Language::Transcript => locale.pick(
                "Follow transcript language",
                "Utiliser la langue de la transcription",
            ),
            Language::English => locale.pick("English", "Anglais"),
            Language::French => locale.pick("French", "Français"),
        }
    }

    pub fn render(
        &self,
        setup: &LocalSetup,
        remote: &remote_inference::Route,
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
                    .text_2xl()
                    .child(language(cx).pick("Meeting summary", "Résumé de la réunion")),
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
                    .aria_label(source.title.clone())
                    .child(source.title.clone()),
            );
        }
        if self.reviewing() {
            let locale = language(cx);
            return panel
                .child(locale.pick(
                    "Save the changes in your text editor, then save the reviewed revision here.",
                    "Enregistrez les modifications dans votre éditeur de texte, puis enregistrez la version relue ici.",
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
                            "summary-review-save",
                            locale
                                .pick("Save reviewed revision", "Enregistrer la version relue")
                                .into(),
                            Reader::save_summary_review,
                            cx,
                        ))
                        .child(button(
                            "summary-review-editor",
                            locale.pick("Open text editor", "Ouvrir l’éditeur de texte").into(),
                            Reader::open_summary_editor,
                            cx,
                        ))
                        .child(button(
                            "summary-review-cancel",
                            locale.pick("Cancel review", "Annuler la relecture").into(),
                            Reader::cancel_summary_review,
                            cx,
                        )),
                );
        }
        let mut actions = div().flex().flex_wrap().gap_2();
        let mut preview = None;
        if let Some(job) = &self.job {
            let progress = job
                .progress
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            preview = Some(progress.preview.clone());
            let phase = if job.handle.is_cancelled() {
                language(cx).pick("Cancelling summary…", "Annulation du résumé…")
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
                language(cx)
                    .pick("Cancel summary", "Annuler le résumé")
                    .into(),
                Reader::cancel_summary,
                cx,
            ));
        } else {
            actions = actions.child(button(
                "summary-back",
                source.origin.back_label(language(cx)).into(),
                Reader::hide_summary,
                cx,
            ));
            if source.origin != SummaryOrigin::Transcript {
                actions = actions.child(button(
                    "summary-open-transcript",
                    language(cx)
                        .pick("Open transcript", "Ouvrir la transcription")
                        .into(),
                    Reader::open_summary_transcript,
                    cx,
                ));
            }
            if writable && self.enabled {
                actions = actions
                    .child(button(
                        "summary-language",
                        self.language_label(language(cx)).into(),
                        Reader::change_summary_language,
                        cx,
                    ))
                    .when(
                        (setup.ready(AssistantTask::Summary) || remote.enabled)
                            && !setup.installing(),
                        |actions| {
                            actions.child(button(
                                "summary-generate",
                                language(cx)
                                    .pick("Generate summary", "Générer le résumé")
                                    .into(),
                                Reader::generate_summary,
                                cx,
                            ))
                        },
                    );
            }
        }
        panel = panel.child(actions);
        if writable {
            if !self.enabled {
                panel = panel.child(disabled_notice(cx));
            } else if remote.enabled {
                panel = panel.child(remote_inference::assistant_notice(
                    remote,
                    ("transcript text", "le texte de la transcription"),
                    cx,
                ));
            } else if !self.generating() {
                panel =
                    panel.child(setup.render_assistant(AssistantTask::Summary, false, false, cx));
            }
        }
        if let Some(preview) = preview {
            if !preview.is_empty() {
                let label = language(cx).pick("Summary draft", "Brouillon du résumé");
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
            return panel.child(
                div().child(
                    language(cx).pick("No saved summaries yet.", "Aucun résumé enregistré."),
                ),
            );
        }
        let mut versions = div().flex().flex_wrap().gap_2();
        for (index, summary) in self.summaries.iter().enumerate().rev() {
            let date = summary.created_at.get(..10).unwrap_or(&summary.created_at);
            versions = versions.child(button(
                ("summary-version", index),
                format!(
                    "{} · {date} · {}",
                    summary.id, summary.source_transcript_version
                ),
                move |reader, cx| {
                    if reader.assistant.selected != index {
                        reader.assistant.selected = index;
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        versions = versions.child(button(
            "summary-copy",
            language(cx).pick("Copy summary", "Copier le résumé").into(),
            Reader::copy_summary,
            cx,
        ));
        if writable && self.summaries.get(self.selected).is_some() {
            versions = versions.child(button(
                "summary-review",
                language(cx)
                    .pick("Review summary", "Relire le résumé")
                    .into(),
                Reader::review_summary,
                cx,
            ));
        }
        panel = panel.child(versions);
        if let Some(version) = self.summaries.get(self.selected) {
            if let Some(source) = &version.revised_from {
                let label = language(cx).pick(
                    format!("Reviewed revision of {source}"),
                    format!("Version relue de {source}"),
                );
                panel = panel.child(
                    div()
                        .id("summary-review-source")
                        .role(Role::Status)
                        .aria_label(label.clone())
                        .child(label),
                );
            }
            let locale = language(cx);
            let notice =
                if version.stale {
                    Some(locale.pick(
                    "The source transcript was edited after this summary was saved.",
                    "La transcription a été modifiée après l’enregistrement de ce résumé.",
                ).to_owned())
                } else if version.source_transcript_version != source.version {
                    Some(locale.pick(
                        format!(
                            "This summary uses transcript {}.",
                            version.source_transcript_version
                        ),
                        format!(
                            "Ce résumé utilise la transcription {}.",
                            version.source_transcript_version
                        ),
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
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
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
        SummaryPhase::ReadingTranscript => {
            locale.pick("Reading the transcript…", "Lecture de la transcription…")
        }
        SummaryPhase::CombiningNotes => locale.pick("Combining notes…", "Regroupement des notes…"),
        SummaryPhase::Generating => locale.pick("Generating summary…", "Génération du résumé…"),
        SummaryPhase::SwitchingEngine => switching_engine(locale),
        SummaryPhase::Retrying => locale.pick(
            "Trying a shorter summary…",
            "Nouvelle tentative avec un résumé plus court…",
        ),
    }
}

pub(super) fn switching_engine(locale: UiLanguage) -> &'static str {
    locale.pick(
        "Starting another local engine…",
        "Démarrage d’un autre moteur local…",
    )
}

pub(super) fn interrupted_for_recording(locale: UiLanguage) -> &'static str {
    locale.pick(
        "The assistant stopped so recording could start.",
        "L’assistant s’est arrêté pour laisser démarrer l’enregistrement.",
    )
}

pub(super) fn assistant_error(error: &SummaryError, locale: UiLanguage) -> String {
    if locale == UiLanguage::English {
        return error.to_string();
    }
    match error {
        SummaryError::Cancelled => "Génération annulée.".into(),
        SummaryError::Deadline => "Le délai de génération a été dépassé.".into(),
        SummaryError::Invalid(message) | SummaryError::Startup(message) | SummaryError::Generation(message) => match message.as_str() {
            "Enter a question that fits the assistant's context." => "Saisissez une question plus courte.".into(),
            "The local model took too long to respond." => "Le modèle local a mis trop de temps à répondre.".into(),
            "The local model server could not accept a connection." => "Le serveur du modèle local n’a pas pu accepter la connexion.".into(),
            "Choose a local assistant engine and model first." => "Choisissez d’abord un moteur et un modèle d’assistant local.".into(),
            "The selected assistant model does not match the catalog download." => "Le modèle sélectionné ne correspond pas au téléchargement du catalogue.".into(),
            "The selected model file changed after it was verified. Recheck the model before generating a summary." => "Le fichier du modèle a été modifié après vérification. Vérifiez le modèle avant de générer un résumé.".into(),
            "This conversation has been moved or removed." => "Cette conversation a été déplacée ou supprimée.".into(),
            "Restore this conversation before asking a question." => "Restaurez cette conversation avant de poser une question.".into(),
            "There is no transcript text available for this question." => "Aucun texte de transcription n’est disponible pour cette question.".into(),
            "The local model could not finish the answer. The conversation was kept as it was." => "Le modèle local n’a pas pu terminer sa réponse. La conversation a été conservée.".into(),
            "The remote model could not finish the answer. The conversation was kept as it was." => "Le modèle à distance n’a pas pu terminer sa réponse. La conversation a été conservée.".into(),
            "The model could not finish this summary. No revision was saved. Try another summary model." => "Le modèle n’a pas terminé ce résumé. Aucune version n’a été enregistrée. Essayez un autre modèle.".into(),
            "Enter a nonempty summary of at most 512 KiB." => "Saisissez un résumé non vide de 512 Kio au maximum.".into(),
            "The original summary changed. Open it again to review." => "Le résumé d’origine a changé. Rouvrez-le pour le relire.".into(),
            "The model could not finish this draft. No revision was saved." => "Le modèle n’a pas terminé ce brouillon. Aucune version n’a été enregistrée.".into(),
            "Add notes or record speech before drafting a recap." => "Ajoutez des notes ou enregistrez la réunion avant de rédiger un compte rendu.".into(),
            "This transcript is too long to summarize within the model's context limit." => "La transcription est trop longue pour le contexte de ce modèle.".into(),
            _ => message.clone(),
        },
        SummaryError::Io(error) => error.to_string(),
        SummaryError::Remote(error) => remote_inference::transport_error(error, locale),
    }
}

pub(super) fn disabled_message(locale: UiLanguage) -> &'static str {
    locale.pick("The assistant is off.", "L’assistant est désactivé.")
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
            locale.pick("Open settings", "Ouvrir les paramètres").into(),
            Reader::show_settings,
            cx,
        ))
}

impl Reader {
    pub(super) fn toggle_assistant(&mut self, cx: &mut Context<Self>) {
        let enabled = self.assistant.enabled;
        self.assistant.enabled = !enabled;
        self.status.clear();
        if let Err(error) = self.try_save_preferences() {
            self.assistant.enabled = enabled;
            self.status = language(cx).pick(
                format!("Could not save your app settings. {error}"),
                format!("Impossible d’enregistrer les paramètres de l’application. {error}"),
            );
        } else if enabled {
            self.cancel_summary(cx);
            self.stop_answer(cx);
            self.cancel_notebook_recap(cx);
            self.cancel_generation_model_test(cx);
        }
        cx.notify();
    }

    fn copy_summary(&mut self, cx: &mut Context<Self>) {
        let Some(summary) = self.assistant.summaries.get(self.assistant.selected) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(summary.content_markdown.clone()));
        self.status = language(cx).pick("Summary copied.", "Résumé copié.").into();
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
                        reader.assistant.source = Some(source);
                        reader.start_pending_summary(cx);
                    }
                    Err(error) => {
                        reader.status = language(cx).pick(
                            format!("Could not open the summaries. {error}"),
                            format!("Impossible d’ouvrir les résumés. {error}"),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn start_pending_summary(&mut self, cx: &mut Context<Self>) {
        if self.assistant.generate_on_open
            && (self.remote_inference.assistant.enabled || !self.local_setup.scanning())
        {
            self.run_summary(true, cx);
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
                self.assistant.review = Some(Review {
                    source: summary.id.clone(),
                    draft: Arc::new(draft),
                });
                self.status.clear();
                self.open_summary_editor(cx);
            }
            Err(error) => {
                self.status = language(cx).pick(
                    format!("Could not open the summary for review. {error}"),
                    format!("Impossible d’ouvrir le résumé pour relecture. {error}"),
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

    fn save_summary_review(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let (Some(review), Some(source)) = (&self.assistant.review, &self.assistant.source) else {
            return;
        };
        let path = source.path.clone();
        let draft = Arc::clone(&review.draft);
        let source = review.source.clone();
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
                    SummaryStore::save_review(&path, &source, &draft.original, &edited)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                let locale = language(cx);
                match result {
                    Ok(summaries) => {
                        reader.assistant.selected = summaries.len().saturating_sub(1);
                        reader.assistant.summaries = summaries;
                        reader.assistant.review = None;
                        reader.status = locale
                            .pick("Reviewed revision saved.", "Version relue enregistrée.")
                            .into();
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

    pub(super) fn change_summary_language(&mut self, cx: &mut Context<Self>) {
        self.assistant.language = match self.assistant.language {
            Language::Transcript => Language::English,
            Language::English => Language::French,
            Language::French => Language::Transcript,
        };
        self.save_preferences();
        cx.notify();
    }

    fn cancel_summary(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.assistant.job {
            job.handle.cancel();
            cx.notify();
        }
    }

    fn generate_summary(&mut self, cx: &mut Context<Self>) {
        self.run_summary(false, cx);
    }

    fn run_summary(&mut self, only_if_missing: bool, cx: &mut Context<Self>) {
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
        let target = match self.assistant_target(AssistantTask::Summary, language(cx)) {
            Ok(target) => target,
            Err(message) => {
                self.status = message.into();
                cx.notify();
                return;
            }
        };
        let requested_language = self.assistant.language.choice();
        let (handle, ticket) = self.assistant_queue.request();
        let flag = handle.flag();
        let locale = language(cx);
        let starting = locale.pick(
            "Checking the selected model…",
            "Vérification du modèle sélectionné…",
        );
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
                        let assistant = target.prepare(locale)?;
                        let model_name = assistant
                            .model
                            .file_name()
                            .and_then(|part| part.to_str())
                            .unwrap_or_default();
                        let source_language =
                            (!source.language.is_empty()).then_some(source.language.as_str());
                        SummaryGenerator::generate_and_append_with_preview(
                            SummaryRequest {
                                session_id: &source.id,
                                session_dir: &source.path,
                                transcript_version: &source.version,
                                transcript: &source.transcript,
                                source_language,
                                requested_language,
                                model_name,
                                model_path: &assistant.model,
                                model_sha256: assistant.sha256.unwrap_or_default(),
                                model_context: calibration::CONTEXT,
                            },
                            &assistant.runtime,
                            cancelled,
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
                        reader.status = language(cx)
                            .pick("Summary saved.", "Résumé enregistré.")
                            .into();
                    }
                    Ok(SummaryOutcome::Existing(summaries)) => {
                        reader.assistant.selected = summaries.len().saturating_sub(1);
                        reader.assistant.summaries = summaries;
                        reader.status = locale
                            .pick(
                                "Summary is already saved.",
                                "Le résumé est déjà enregistré.",
                            )
                            .into();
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
