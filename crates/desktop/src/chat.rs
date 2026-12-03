use super::{
    Reader,
    assistant::{assistant_error, interrupted_for_recording},
    assistant_queue::JobHandle,
    button,
    runtime_setup::AssistantTask,
    text_entry::TextEntry,
    timestamp,
};
use crate::appearance::{Language, colors, language};
use gpui::{
    ClipboardItem, Context, Entity, Focusable, FontWeight, Role, ScrollHandle, Window, div,
    prelude::*,
};
use localscribe_assistant::{
    SummaryError, calibration,
    chat_store::{AnswerLine, ChatLog, ChatStore, ChatThread, ChatTurn, EvidenceReference},
    evidence::resolve_evidence,
    question::{QuestionPhase, QuestionProgress, QuestionRequest, answer},
};
use localscribe_notebook::{Notebook, matters};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone)]
enum ChatScope {
    Meeting {
        path: PathBuf,
        version: String,
        readonly: bool,
    },
    Matter {
        library: PathBuf,
        id: String,
    },
}

impl ChatScope {
    fn folder(&self) -> PathBuf {
        match self {
            Self::Meeting { path, .. } => path.clone(),
            Self::Matter { library, id } => library.join("matters").join(id),
        }
    }

    fn writable(&self) -> bool {
        !matches!(self, Self::Meeting { readonly: true, .. })
    }

    fn notebooks(
        &self,
        locale: Language,
        recent_pair: bool,
    ) -> io::Result<(Vec<Notebook>, Vec<String>)> {
        match self {
            Self::Meeting { path, version, .. } => {
                Ok((vec![Notebook::open_version(path, version)?], Vec::new()))
            }
            Self::Matter { library, id } => {
                let mut matter = matters::open_with_sessions(library, id)?.ok_or_else(|| {
                    io::Error::other(locale.pick(
                        "This collection could not be opened.",
                        "Impossible d’ouvrir cette collection.",
                    ))
                })?;
                if recent_pair {
                    matter.sessions.sort_by_cached_key(|s| {
                        std::cmp::Reverse(
                            s.started_at_utc
                                .as_deref()
                                .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok()),
                        )
                    });
                    if matter.sessions.len() < 2 {
                        return Err(io::Error::other(locale.pick(
                            "This comparison needs two meetings.",
                            "Cette comparaison nécessite deux réunions.",
                        )));
                    }
                    matter.sessions.truncate(2);
                }
                let mut notebooks = Vec::new();
                let mut unavailable = Vec::new();
                for listing in matter.sessions {
                    match Notebook::open(&listing.path) {
                        Ok(notebook) => notebooks.push(notebook),
                        Err(_) => unavailable.push(
                            listing
                                .path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                        ),
                    }
                }
                Ok((notebooks, unavailable))
            }
        }
    }

    fn open_evidence(
        &self,
        evidence: &EvidenceReference,
        locale: Language,
    ) -> io::Result<EvidencePreview> {
        let unavailable = || {
            io::Error::other(locale.pick(
                "The cited recording is no longer available in this scope.",
                "L’enregistrement cité n’est plus disponible dans cet espace.",
            ))
        };
        match self {
            Self::Meeting {
                path,
                version,
                readonly,
            } => {
                if version != &evidence.version_id {
                    return Err(unavailable());
                }
                evidence_at(path, *readonly, evidence, locale)
            }
            Self::Matter { library, id } => {
                let matter = matters::open_with_sessions(library, id)?.ok_or_else(unavailable)?;
                let mut matches = matter
                    .sessions
                    .into_iter()
                    .filter(|item| item.id == evidence.session_id);
                let item = matches.next().ok_or_else(unavailable)?;
                if matches.next().is_some() {
                    return Err(unavailable());
                }
                let book = Notebook::open(&item.path)?;
                if book.id != evidence.session_id
                    || book.active_version != evidence.version_id
                    || !book.matter_ids.iter().any(|matter_id| matter_id == id)
                {
                    return Err(unavailable());
                }
                checked_preview(item.path, false, book, evidence, locale)
            }
        }
    }
}

fn evidence_at(
    path: &Path,
    readonly: bool,
    reference: &EvidenceReference,
    locale: Language,
) -> io::Result<EvidencePreview> {
    let notebook = Notebook::open_version(path, &reference.version_id)?;
    checked_preview(path.to_owned(), readonly, notebook, reference, locale)
}

fn checked_preview(
    path: PathBuf,
    readonly: bool,
    book: Notebook,
    reference: &EvidenceReference,
    locale: Language,
) -> io::Result<EvidencePreview> {
    let index = resolve_evidence(&book, reference).ok_or_else(|| {
        io::Error::other(
            locale.pick("The cited text or its timing has changed. Ask again for a current source.", "Le texte cité ou son horodatage a changé. Reposez la question pour obtenir une source à jour."),
        )
    })?;
    Ok(EvidencePreview {
        path,
        readonly,
        book,
        index,
        reference: reference.clone(),
    })
}

struct EvidencePreview {
    path: PathBuf,
    readonly: bool,
    book: Notebook,
    index: usize,
    reference: EvidenceReference,
}

#[derive(Default)]
struct AskText {
    phase: String,
    preview: String,
}

struct AskJob {
    question: String,
    handle: JobHandle,
    text: Arc<Mutex<AskText>>,
}

pub(super) struct ChatPanel {
    scope: ChatScope,
    title: String,
    log: ChatLog,
    selected: Option<String>,
    question: Entity<TextEntry>,
    renaming: Option<Entity<TextEntry>>,
    archived_visible: bool,
    focus_input: bool,
    recent_pair: bool,
    evidence: Option<EvidencePreview>,
    showing_transcript: bool,
    previous_tools: Option<super::library_tools::LibraryTools>,
    conversation_scroll: ScrollHandle,
    job: Option<AskJob>,
}

impl ChatPanel {
    pub fn visible(&self) -> bool {
        !self.showing_transcript
    }

    pub fn working(&self) -> bool {
        self.job.is_some()
    }

    fn selected_thread(&self) -> Option<&ChatThread> {
        let id = self.selected.as_deref()?;
        self.log.chats.iter().find(|thread| thread.id == id)
    }

    fn can_ask(&self) -> bool {
        self.scope.writable()
            && self.selected_thread().is_none_or(|thread| !thread.archived)
            && !self.working()
    }

    pub fn render(
        &self,
        assistant_enabled: bool,
        setup: &super::runtime_setup::LocalSetup,
        remote: &super::remote_inference::Route,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let heading = div().flex().flex_wrap().gap_3().items_center().child(
            div()
                .id("questions-heading")
                .role(Role::Heading)
                .aria_level(2)
                .text_2xl()
                .child({
                    let title = &self.title;
                    language(cx).pick(
                        format!("Ask about {title}"),
                        format!("Questions sur {title}"),
                    )
                }),
        );
        let mut panel =
            div()
                .flex()
                .flex_col()
                .min_h_0()
                .flex_1()
                .gap_3()
                .child(if self.working() {
                    heading.child(button(
                        "chat-stop",
                        language(cx)
                            .pick("Cancel answer", "Annuler la réponse")
                            .into(),
                        Reader::stop_answer,
                        cx,
                    ))
                } else {
                    heading.child(button(
                        "chat-close",
                        language(cx).pick("Back", "Retour").into(),
                        Reader::close_chat,
                        cx,
                    ))
                });

        if let Some(evidence) = &self.evidence {
            let row = &evidence.book.transcript[evidence.index];
            return panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded_md()
                    .p_3()
                    .bg(colors(cx).surface)
                    .child(div().text_lg().child(evidence.book.title.clone()))
                    .child(div().text_sm().child(format!(
                        "{} · {} · {}",
                        if row.timing_unavailable {
                            format!("#{}", row.seq.saturating_add(1))
                        } else {
                            timestamp(row.start_ms)
                        },
                        row.label,
                        super::notebook_actions::version_label(
                            &evidence.book.active_version,
                            language(cx)
                        )
                    )))
                    .child(row.text.clone())
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(button(
                                "chat-open-cited-line",
                                language(cx)
                                    .pick(
                                        "Open transcript at quote",
                                        "Ouvrir la transcription à la citation",
                                    )
                                    .into(),
                                Reader::open_cited_transcript,
                                cx,
                            ))
                            .child(button(
                                "chat-close-cited-line",
                                language(cx)
                                    .pick("Back to conversation", "Retour à la conversation")
                                    .into(),
                                Reader::dismiss_evidence,
                                cx,
                            )),
                    ),
            );
        }

        if !self.working() {
            panel = panel.child(self.thread_controls(cx));
        }
        let mut history = div()
            .id("chat-history")
            .flex()
            .flex_col()
            .gap_3()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .track_scroll(&self.conversation_scroll);
        if let Some(thread) = self.selected_thread() {
            for turn in &thread.turns {
                history = history.child(render_turn(turn, cx));
            }
        }
        if let Some(job) = &self.job {
            let state = job.text.lock().unwrap_or_else(|error| error.into_inner());
            let phase = if job.handle.is_cancelled() {
                language(cx).pick("Cancelling answer…", "Annulation de la réponse…")
            } else {
                &state.phase
            };
            history = history.child(
                div()
                    .rounded_md()
                    .p_3()
                    .bg(colors(cx).surface)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(job.question.clone()),
                    )
                    .child(
                        div()
                            .id("chat-progress")
                            .role(Role::Status)
                            .aria_label(phase.to_owned())
                            .text_sm()
                            .child(phase.to_owned()),
                    )
                    .when(!state.preview.is_empty(), |turn| {
                        turn.child(div().text_sm().text_color(colors(cx).muted).child(
                            language(cx).pick(
                                "Draft · sources will be checked when complete",
                                "Brouillon · les sources seront vérifiées à la fin",
                            ),
                        ))
                        .child(state.preview.clone())
                    }),
            );
        }
        panel = panel.child(history);
        if self.can_ask() && self.renaming.is_none() {
            if !assistant_enabled {
                return panel.child(super::assistant::disabled_notice(cx));
            }
            if (!remote.enabled && !setup.ready(AssistantTask::Question)) || setup.installing() {
                return panel.child(setup.render_assistant(
                    AssistantTask::Question,
                    false,
                    false,
                    cx,
                ));
            }
            if remote.enabled {
                panel = panel.child(super::remote_inference::assistant_notice(
                    remote,
                    ("your question, conversation history and relevant transcript excerpts", "votre question, l’historique de la conversation et des extraits de transcription pertinents"),
                    cx,
                ));
            }
            let l = language(cx);
            let mut recipes = div().flex().flex_wrap().gap_2();
            for (i,(label,prompt)) in [
                (l.pick("Decisions","Décisions"),l.pick("What decisions were made? Cite each decision and its reasoning.", "Quelles décisions ont été prises ? Citez chaque décision et sa justification.")),
                (l.pick("Action items","Actions à suivre"),l.pick("List the next actions, owners and deadlines that were explicitly mentioned. Cite each source.", "Liste les actions, responsables et échéances explicitement mentionnés. Cite chaque source.")),
                (l.pick("Open questions","Questions ouvertes"),l.pick("Which questions remained unanswered? Cite where each one was raised.", "Quelles questions restent ouvertes ? Cite le passage où chacune a été posée.")),
            ].into_iter().enumerate() {
                recipes = recipes.child(button(("chat-recipe",i),label.into(),move |r,cx|r.choose_chat_recipe(prompt,false,cx),cx));
            }
            if matches!(self.scope, ChatScope::Matter { .. }) {
                recipes=recipes.child(button("chat-recipe-delta",l.pick("What changed since last time?","Qu’est-ce qui a changé ?").into(),
                    move |r,cx|r.choose_chat_recipe(l.pick("Compare the two most recent meetings. Which decisions, owners or dates changed, what stayed open, and which meeting supports each claim? Cite both meetings.", "Compare les deux dernières réunions. Quelles décisions, attributions ou dates ont changé, et quelles questions restent ouvertes ? Cite les deux réunions."),true,cx),cx));
                if self.recent_pair {
                    recipes = recipes.child(button(
                        "chat-all-meetings",
                        l.pick(
                            "Search all meetings again",
                            "Rechercher dans toutes les réunions",
                        )
                        .into(),
                        |r, cx| {
                            if let Some(panel) = r.chat.as_mut() {
                                panel.recent_pair = false;
                                panel.selected = None;
                            }
                            cx.notify();
                        },
                        cx,
                    ));
                    panel = panel.child(l.pick(
                        "Sources for this question · last two meetings",
                        "Sources pour cette question · deux dernières réunions",
                    ));
                }
            }
            panel = panel.child(recipes);
            panel = panel.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(self.question.clone())
                    .child(button(
                        "ask-transcript",
                        language(cx).pick("Ask", "Envoyer").into(),
                        Reader::submit_chat,
                        cx,
                    )),
            );
        } else if self.selected_thread().is_some_and(|thread| thread.archived) {
            panel = panel.child(div().text_sm().child(language(cx).pick(
                "Restore this conversation to continue it.",
                "Restaurez cette conversation pour la poursuivre.",
            )));
        } else if !self.scope.writable() {
            panel = panel.child(div().text_sm().child(language(cx).pick(
                "Open a local working copy to ask a question.",
                "Ouvrez une copie de travail locale pour poser une question.",
            )));
        }
        panel
    }

    fn thread_controls(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let mut row = div().flex().flex_col().gap_2();
        if let Some(input) = &self.renaming {
            return row.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(input.clone())
                    .child(button(
                        "chat-save-name",
                        language(cx).pick("Save name", "Enregistrer le nom").into(),
                        Reader::submit_chat,
                        cx,
                    ))
                    .child(button(
                        "chat-cancel-name",
                        language(cx).pick("Cancel", "Annuler").into(),
                        Reader::cancel_chat_rename,
                        cx,
                    )),
            );
        }
        let mut choices = div().flex().flex_wrap().gap_2().items_center();
        let has_archived = self.log.chats.iter().any(|thread| thread.archived);
        for (index, thread) in self.log.chats.iter().enumerate() {
            if thread.archived && !self.archived_visible {
                continue;
            }
            let title = if thread.archived {
                {
                    let name = &thread.name;
                    language(cx).pick(format!("{name} · Archived"), format!("{name} · Archivée"))
                }
            } else {
                thread.name.clone()
            };
            if self.selected.as_deref() == Some(&thread.id) {
                choices = choices.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(colors(cx).selected)
                        .child(title),
                );
            } else {
                let selected = thread.id.clone();
                choices = choices.child(button(
                    ("chat-thread", index),
                    title,
                    move |reader, cx| reader.select_chat_thread(&selected, cx),
                    cx,
                ));
            }
        }
        if self.scope.writable() {
            choices = choices.child(button(
                "chat-new",
                language(cx)
                    .pick("New conversation", "Nouvelle conversation")
                    .into(),
                Reader::new_chat_thread,
                cx,
            ));
            if let Some(thread) = self.selected_thread() {
                choices = choices
                    .child(button(
                        "chat-rename",
                        language(cx).pick("Rename", "Renommer").into(),
                        Reader::rename_chat_thread,
                        cx,
                    ))
                    .child(button(
                        "chat-archive",
                        if thread.archived {
                            language(cx).pick("Restore", "Restaurer")
                        } else {
                            language(cx).pick("Archive", "Archiver")
                        }
                        .into(),
                        Reader::archive_chat_thread,
                        cx,
                    ));
            }
        }
        if has_archived {
            choices = choices.child(button(
                "chat-show-archived",
                if self.archived_visible {
                    language(cx).pick("Hide archived", "Masquer les archives")
                } else {
                    language(cx).pick("Show archived", "Afficher les archives")
                }
                .into(),
                Reader::toggle_archived_chats,
                cx,
            ));
        }
        row = row.child(choices);
        row
    }
}

fn render_turn(turn: &ChatTurn, cx: &mut Context<Reader>) -> impl IntoElement {
    let mut entry = div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .bg(colors(cx).surface)
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(turn.question.clone()),
        );
    let locale = language(cx);
    if let Some(coverage) = &turn.transcript_coverage {
        let reviewed = coverage.reviewed_lines;
        let available = coverage.available_lines;
        let missing = coverage.unavailable_recordings;
        let mut detail = locale.pick(
            format!("Reviewed {reviewed} of {available} available transcript lines."),
            format!("{reviewed} lignes de transcription consultées sur {available} disponibles."),
        );
        if missing > 0 {
            detail.push_str(&locale.pick(
                format!(" Unavailable linked recordings: {missing}."),
                format!(" Enregistrements liés indisponibles : {missing}."),
            ));
        }
        entry = entry.child(div().text_sm().child(detail));
    } else if let Some(disclosure) = &turn.disclosure {
        entry = entry.child(div().text_sm().child(disclosure.clone()));
    }
    for (index, line) in turn.lines.iter().enumerate() {
        entry = entry.child(render_line(line, format!("{}-{index}", turn.id), cx));
    }
    if turn.lines.is_empty() {
        entry = entry.child(turn.answer_markdown.clone());
    }
    let markdown = turn.answer_markdown.clone();
    entry.child(div().flex().gap_2().child(button(
        gpui::SharedString::from(format!("chat-copy-{}", turn.id)),
        language(cx).pick("Copy answer", "Copier la réponse").into(),
        move |reader, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(markdown.clone()));
            reader.status = language(cx)
                .pick("Answer copied.", "Réponse copiée.")
                .into();
            cx.notify();
        },
        cx,
    )))
}

fn render_line(line: &AnswerLine, key: String, cx: &mut Context<Reader>) -> impl IntoElement {
    let mut view = div().flex().flex_col().gap_1();
    if !line.text.trim().is_empty() {
        let text = line.text.trim();
        let stripped = text.strip_prefix("- ").or_else(|| text.strip_prefix("* "));
        let heading = text.trim_start_matches('#').trim();
        if heading.len() != text.len() && text.starts_with('#') {
            view = view.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading.to_owned()),
            );
        } else {
            view = view.child(stripped.map_or_else(|| text.to_owned(), |body| format!("• {body}")));
        }
    }
    let mut citations = div().flex().flex_wrap().items_center().gap_2();
    for (index, chip) in line.chips.iter().enumerate() {
        if let Some(reference) = chip
            .evidence
            .clone()
            .filter(|reference| chip.verified && !reference.version_id.is_empty())
        {
            let location = if reference.timing_unavailable {
                chip.stamp.clone()
            } else {
                timestamp(reference.start_ms)
            };
            let time = format!("Source · {location}");
            citations = citations.child(button(
                gpui::SharedString::from(format!("chat-evidence-{key}-{index}")),
                time,
                move |reader, cx| reader.show_chat_evidence(reference.clone(), cx),
                cx,
            ));
        } else {
            citations = citations.child(div().text_sm().text_color(colors(cx).warning).child({
                let stamp = &chip.stamp;
                language(cx).pick(
                    format!("Unresolved · {stamp}"),
                    format!("Non vérifiée · {stamp}"),
                )
            }));
        }
    }
    if line.unverifiable {
        citations = citations.child(
            div()
                .text_sm()
                .text_color(colors(cx).warning)
                .child(match line.reason.as_deref() {
                    Some("no evidence citation") => language(cx)
                        .pick("No source citation", "Aucune source citée")
                        .to_owned(),
                    _ => language(cx)
                        .pick("No matching quote", "Aucune citation correspondante")
                        .to_owned(),
                }),
        );
    }
    view.child(citations)
}

impl Reader {
    pub(super) fn chat_visible(&self) -> bool {
        self.chat.as_ref().is_some_and(ChatPanel::visible)
    }

    pub(super) fn chat_working(&self) -> bool {
        self.chat.as_ref().is_some_and(ChatPanel::working)
    }

    pub(super) fn has_chat_return(&self) -> bool {
        self.chat
            .as_ref()
            .is_some_and(|panel| panel.showing_transcript)
    }

    pub(super) fn focus_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat
            && panel.visible()
            && panel.focus_input
        {
            panel.focus_input = false;
            let input = panel.renaming.as_ref().unwrap_or(&panel.question);
            if panel.renaming.is_some()
                || (self.assistant.enabled
                    && panel.can_ask()
                    && !self.local_setup.installing()
                    && (self.remote_inference.assistant.enabled
                        || self.local_setup.ready(AssistantTask::Question)))
            {
                window.focus(&input.focus_handle(cx), cx);
            }
        }
    }

    pub(super) fn show_meeting_chat(&mut self, cx: &mut Context<Self>) {
        let Some(book) = &self.notebook else { return };
        let path = self
            .local_path
            .clone()
            .map(|path| (path, false))
            .or_else(|| {
                self.snapshot
                    .as_ref()
                    .map(|directory| (directory.path().join("notebook"), true))
            });
        let Some((path, readonly)) = path else { return };
        let scope = ChatScope::Meeting {
            path,
            version: book.active_version.clone(),
            readonly,
        };
        self.open_chat(scope, book.title.clone(), cx);
    }

    pub(super) fn show_matter_chat(
        &mut self,
        library: PathBuf,
        id: String,
        title: String,
        cx: &mut Context<Self>,
    ) {
        self.open_chat(ChatScope::Matter { library, id }, title, cx);
    }

    fn open_chat(&mut self, scope: ChatScope, title: String, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() || self.chat_working() {
            return;
        }
        let folder = scope.folder();
        self.refresh_local_setup(cx);
        self.playback = None;
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { ChatStore::load(&folder) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(log) => {
                        let selected = log
                            .chats
                            .iter()
                            .find(|thread| !thread.archived)
                            .map(|thread| thread.id.clone());
                        let scroll = ScrollHandle::new();
                        scroll.scroll_to_bottom();
                        reader.chat = Some(ChatPanel {
                            scope,
                            title,
                            log,
                            selected,
                            question: new_question(cx),
                            renaming: None,
                            archived_visible: false,
                            focus_input: true,
                            recent_pair: false,
                            evidence: None,
                            showing_transcript: false,
                            previous_tools: None,
                            conversation_scroll: scroll,
                            job: None,
                        });
                    }
                    Err(error) => {
                        reader.status = language(cx).pick(
                            format!("Could not open the conversations. {error}"),
                            format!("Impossible d’ouvrir les conversations. {error}"),
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close_chat(&mut self, cx: &mut Context<Self>) {
        if self.chat_working() || self.loading || self.local_setup.installing() {
            return;
        }
        if let Some(panel) = self.chat.take()
            && panel.previous_tools.is_some()
        {
            self.tools = panel.previous_tools;
        }
        self.status.clear();
        cx.notify();
    }

    pub(super) fn return_to_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat {
            panel.showing_transcript = false;
            self.playback = None;
            self.status.clear();
            cx.notify();
        }
    }

    fn select_chat_thread(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat
            && !panel.working()
            && !self.loading
        {
            panel.selected = Some(id.to_owned());
            panel.renaming = None;
            panel.conversation_scroll.scroll_to_bottom();
            cx.notify();
        }
    }

    fn toggle_archived_chats(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat
            && !self.loading
        {
            panel.archived_visible = !panel.archived_visible;
            if !panel.archived_visible
                && panel
                    .selected_thread()
                    .is_some_and(|thread| thread.archived)
            {
                panel.selected = panel
                    .log
                    .chats
                    .iter()
                    .find(|thread| !thread.archived)
                    .map(|thread| thread.id.clone());
            }
            cx.notify();
        }
    }

    fn rename_chat_thread(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.chat else { return };
        let Some(thread) = panel.selected_thread() else {
            return;
        };
        let name = thread.name.clone();
        panel.renaming = Some(cx.new(|cx| {
            TextEntry::with_value(
                cx.focus_handle(),
                language(cx).pick("Conversation name", "Nom de la conversation"),
                name,
            )
        }));
        panel.focus_input = true;
        cx.notify();
    }

    fn cancel_chat_rename(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat
            && !self.loading
        {
            panel.renaming = None;
            cx.notify();
        }
    }

    fn new_chat_thread(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &self.chat else { return };
        let mut ordinal = panel.log.chats.len() + 1;
        while panel
            .log
            .chats
            .iter()
            .any(|thread| thread.name == format!("Chat {ordinal}"))
        {
            ordinal += 1;
        }
        self.change_chat(
            move |folder| {
                let (log, id) = ChatStore::create_thread(folder, &format!("Chat {ordinal}"))?;
                Ok((log, Some(id)))
            },
            cx,
        );
    }

    fn archive_chat_thread(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.chat.as_ref().and_then(ChatPanel::selected_thread) else {
            return;
        };
        let id = thread.id.clone();
        let archived = !thread.archived;
        self.change_chat(
            move |folder| {
                let log = ChatStore::set_archived(folder, &id, archived)?;
                Ok((log, Some(id)))
            },
            cx,
        );
    }

    fn change_chat(
        &mut self,
        mutation: impl FnOnce(&Path) -> io::Result<(ChatLog, Option<String>)> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.chat else { return };
        if self.loading || panel.working() || !panel.scope.writable() {
            return;
        }
        let folder = panel.scope.folder();
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async move { mutation(&folder) }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok((log, id)) => {
                        if let Some(panel) = &mut reader.chat {
                            panel.log = log;
                            panel.selected = id;
                            panel.archived_visible |= panel
                                .selected_thread()
                                .is_some_and(|thread| thread.archived);
                            panel.renaming = None;
                            panel.focus_input = true;
                            panel.conversation_scroll.scroll_to_bottom();
                        }
                    }
                    Err(error) => {
                        reader.status = language(cx).pick(
                            format!("Could not save the conversation. {error}"),
                            format!("Impossible d’enregistrer la conversation. {error}"),
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_chat_recipe(&mut self, prompt: &str, recent_pair: bool, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat {
            if panel.recent_pair != recent_pair {
                panel.selected = None;
            }
            panel.recent_pair = recent_pair;
            panel
                .question
                .update(cx, |input, cx| input.set_value(prompt, cx));
            panel.focus_input = true;
            cx.notify();
        }
    }

    pub(super) fn submit_chat(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &self.chat else { return };
        if let Some(input) = &panel.renaming {
            let Some(id) = panel.selected.clone() else {
                return;
            };
            let name = input.read(cx).value().trim().to_owned();
            self.change_chat(
                move |folder| {
                    let log = ChatStore::rename_thread(folder, &id, &name)?;
                    Ok((log, Some(id)))
                },
                cx,
            );
        } else {
            self.ask_transcript(cx);
        }
    }

    fn ask_transcript(&mut self, cx: &mut Context<Self>) {
        let target = self.assistant_target(AssistantTask::Question, language(cx));
        let Some(panel) = &mut self.chat else { return };
        if !panel.can_ask() || self.loading || self.local_setup.installing() {
            return;
        }
        let question = panel.question.read(cx).value().trim().to_owned();
        if question.is_empty() {
            return;
        }
        let target = match target {
            Ok(target) => target,
            Err(message) => {
                self.status = message.into();
                cx.notify();
                return;
            }
        };
        let recent_pair = panel.recent_pair;
        let scope = panel.scope.clone();
        let thread_id = panel.selected.clone();
        let locale = language(cx);
        let (handle, ticket) = self.assistant_queue.request();
        let flag = handle.flag();
        let starting = locale.pick("Opening the transcript…", "Ouverture de la transcription…");
        let progress = Arc::new(Mutex::new(AskText {
            phase: starting.into(),
            ..Default::default()
        }));
        panel.job = Some(AskJob {
            question: question.clone(),
            handle,
            text: Arc::clone(&progress),
        });
        panel.conversation_scroll.scroll_to_bottom();
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let waiting_status = Arc::clone(&progress);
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
                        let (notebooks, unavailable) = scope.notebooks(locale, recent_pair)?;
                        let assistant = target.prepare(locale)?;
                        answer(
                            QuestionRequest {
                                scope_dir: &scope.folder(),
                                notebooks: &notebooks,
                                unavailable_session_ids: &unavailable,
                                thread_id: thread_id.as_deref(),
                                question: &question,
                                model_path: &assistant.model,
                                model_sha256: assistant.sha256,
                                model_context: calibration::CONTEXT,
                            },
                            &assistant.runtime,
                            &cancelled,
                            |update| {
                                let mut state =
                                    progress.lock().unwrap_or_else(|error| error.into_inner());
                                match update {
                                    QuestionProgress::Phase(phase) => {
                                        state.phase = question_phase(phase, locale).into();
                                        state.preview.clear();
                                    }
                                    QuestionProgress::Preview(text) => {
                                        state.preview = text.to_owned()
                                    }
                                }
                            },
                        )
                    },
                )
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.continue_speaker_detection(cx);
                if let Some(panel) = &mut reader.chat {
                    let Some(job) = &panel.job else { return };
                    if !job.handle.matches(&flag) {
                        return;
                    }
                    let was_interrupted = job.handle.interrupted_by_recording();
                    panel.job = None;
                    match result {
                        Ok((log, thread_id)) => {
                            panel.log = log;
                            panel.selected = Some(thread_id);
                            panel.question = new_question(cx);
                            panel.focus_input = true;
                            panel.conversation_scroll.scroll_to_bottom();
                        }
                        Err(SummaryError::Cancelled) if was_interrupted => {
                            reader.status = interrupted_for_recording(locale).into();
                        }
                        Err(SummaryError::Cancelled) => {
                            reader.status = language(cx)
                                .pick("Answer cancelled.", "Réponse annulée.")
                                .into()
                        }
                        Err(error) => {
                            let error = assistant_error(&error, locale);
                            reader.status = locale.pick(
                                format!("Could not answer. {error}"),
                                format!("Impossible de répondre. {error}"),
                            );
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(170))
                    .await;
                if !reader
                    .update(cx, |reader, cx| {
                        if let Some(panel) = &reader.chat
                            && panel.working()
                        {
                            panel.conversation_scroll.scroll_to_bottom();
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn stop_answer(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.chat.as_ref().and_then(|panel| panel.job.as_ref()) {
            job.handle.cancel();
            cx.notify();
        }
    }

    fn show_chat_evidence(&mut self, reference: EvidenceReference, cx: &mut Context<Self>) {
        let Some(panel) = &self.chat else { return };
        if self.loading || panel.working() {
            return;
        }
        let scope = panel.scope.clone();
        let locale = language(cx);
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { scope.open_evidence(&reference, locale) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(evidence) => {
                        if let Some(panel) = &mut reader.chat {
                            panel.evidence = Some(evidence);
                        }
                    }
                    Err(error) => reader.status = error.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn dismiss_evidence(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.chat
            && !self.loading
        {
            panel.evidence = None;
            self.status.clear();
            cx.notify();
        }
    }

    fn open_cited_transcript(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(evidence) = self.chat.as_ref().and_then(|panel| panel.evidence.as_ref()) else {
            return;
        };
        let path = evidence.path.clone();
        let readonly = evidence.readonly;
        let reference = evidence.reference.clone();
        let locale = language(cx);
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { evidence_at(&path, readonly, &reference, locale) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if let Some(panel) = &mut reader.chat {
                    panel.evidence = None;
                    match result {
                        Ok(evidence) => {
                            panel.showing_transcript = true;
                            if reader.tools.is_some() {
                                panel.previous_tools = reader.tools.take();
                            }
                            reader.show_notebook(evidence.book);
                            if !evidence.readonly {
                                reader.local_path = Some(evidence.path);
                                reader.snapshot = None;
                                reader.shared_revision = None;
                            }
                            reader.focus_transcript_row(evidence.index, cx);
                        }
                        Err(error) => reader.status = error.to_string(),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn new_question(cx: &mut Context<Reader>) -> Entity<TextEntry> {
    cx.new(|cx| {
        TextEntry::localized(
            cx.focus_handle(),
            "Ask a question about the transcript",
            "Posez une question sur la transcription",
        )
    })
}

fn question_phase(phase: QuestionPhase, locale: Language) -> &'static str {
    match phase {
        QuestionPhase::FindingEvidence => locale.pick(
            "Finding transcript evidence…",
            "Recherche dans la transcription…",
        ),
        QuestionPhase::CheckingModel => locale.pick(
            "Checking the selected model…",
            "Vérification du modèle sélectionné…",
        ),
        QuestionPhase::Answering => locale.pick(
            "Answering from the transcript…",
            "Génération d’une réponse à partir de la transcription…",
        ),
        QuestionPhase::SwitchingEngine => super::assistant::switching_engine(locale),
        QuestionPhase::Retrying => locale.pick(
            "Trying a shorter answer…",
            "Nouvelle tentative avec une réponse plus courte…",
        ),
        QuestionPhase::CheckingQuotes => {
            locale.pick("Checking quoted sources…", "Vérification des citations…")
        }
    }
}

#[cfg(test)]
mod evidence_scope_tests {
    use super::*;
    use localscribe_assistant::evidence::build_context;
    use std::fs;

    fn session(root: &Path, folder: &str, id: &str, collections: &[&str]) -> Notebook {
        let path = root.join("sessions").join(folder);
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("session.json"),
            serde_json::json!({
                "schemaVersion": 4, "id": id, "endedAtUtc": "2026-10-10T09:00:20Z",
                "activeVersion": "v1", "durationMs": 20_000
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            path.join("meta.json"),
            serde_json::json!({"schemaVersion": 2, "title": id, "matterIds": collections})
                .to_string(),
        )
        .unwrap();
        fs::write(path.join("transcript.jsonl"),
            r#"{"seq":0,"kind":"segment","source":"Remote","startMs":3000,"endMs":5500,"text":"The budget was 5000 euros."}"#,
        ).unwrap();
        Notebook::open(&path).unwrap()
    }

    fn citation(book: &Notebook) -> EvidenceReference {
        let evidence = build_context("budget", std::slice::from_ref(book), 4096);
        let (lines, unresolved) = evidence.validate(r#""The budget was 5000 euros." [E1]"#);
        assert_eq!(unresolved, 0);
        lines[0].chips[0].evidence.clone().unwrap()
    }

    #[test]
    fn collection_citations_open_only_current_unique_linked_meetings() {
        let root = tempfile::tempdir().unwrap();
        let matter = root.path().join("matters").join("alpha");
        fs::create_dir_all(&matter).unwrap();
        fs::write(
            matter.join("matter.json"),
            r#"{"schemaVersion":2,"id":"alpha","name":"Alpha"}"#,
        )
        .unwrap();
        let included = session(root.path(), "other-folder", "included", &["alpha"]);
        let outsider = session(root.path(), "outsider", "outsider", &[]);
        let scope = ChatScope::Matter {
            library: root.path().to_owned(),
            id: "alpha".into(),
        };
        let own = citation(&included);
        assert!(scope.open_evidence(&own, Language::English).is_ok());
        assert!(
            scope
                .open_evidence(&citation(&outsider), Language::English)
                .is_err()
        );

        let path = root.path().join("sessions/other-folder/meta.json");
        fs::write(
            &path,
            r#"{"schemaVersion":2,"title":"included","matterIds":[]}"#,
        )
        .unwrap();
        assert!(scope.open_evidence(&own, Language::English).is_err());
        fs::write(
            &path,
            r#"{"schemaVersion":2,"title":"included","matterIds":["alpha"]}"#,
        )
        .unwrap();
        session(root.path(), "duplicate-folder", "included", &["alpha"]);
        assert!(scope.open_evidence(&own, Language::English).is_err());
    }

    #[test]
    fn single_meeting_citation_cannot_change_the_selected_version() {
        let root = tempfile::tempdir().unwrap();
        let book = session(root.path(), "meeting", "one", &[]);
        let scope = ChatScope::Meeting {
            path: root.path().join("sessions/meeting"),
            version: "v2".into(),
            readonly: false,
        };
        assert!(
            scope
                .open_evidence(&citation(&book), Language::French)
                .is_err()
        );
    }
}
