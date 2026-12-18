mod backfill;

use super::{SpeakerNotebook, add_warning, anonymous_speaker, displayed_speakers, update_summary};
use crate::{
    Reader,
    appearance::{Language, colors, language},
    button,
    preferences::preference_file,
    text_entry::TextEntry,
};
use gpui::{Context, Entity, Role, div, prelude::*};
use sonafolio_notebook::{
    Notebook, SpeakerAnalysis, TextChange, TranscriptRow,
    matters::MatterRosterMember,
    rename_speaker_cluster,
    speaker_hints::{self, TileCue, TileKind},
    vocabulary::{collections, session_library},
};
use sonafolio_speakers::{
    LocalSpeakers, TimeRange,
    profiles::{VoicePerson, VoiceProfileStore, VoiceRegistry, VoiceSampleSource, VoiceSuggestion},
};
use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum VoiceScope {
    Automatic,
    All,
}

#[derive(Default)]
pub(super) struct VoiceReview {
    editor: Option<VoiceEditor>,
    suggestions: BTreeMap<String, VoiceSuggestion>,
    checked: bool,
    matching: Option<Arc<AtomicBool>>,
    enrollment: Option<Arc<AtomicBool>>,
    profiles: Option<VoiceRegistry>,
    deletion: Option<VoiceDeletion>,
    backfill: Option<backfill::VoiceBackfill>,
}

struct VoiceEditor {
    needs_focus: bool,
    row: TranscriptRow,
    input: Entity<TextEntry>,
    person: Option<(String, String)>,
    remember: bool,
}

#[derive(Clone)]
enum NameSuggestion {
    VoiceProfile(String, String),
    Remembered(String),
    MeetingCue(String),
}

impl NameSuggestion {
    fn name(&self) -> &str {
        match self {
            Self::VoiceProfile(_, name) | Self::Remembered(name) | Self::MeetingCue(name) => name,
        }
    }

    fn source(&self, locale: Language) -> &'static str {
        match self {
            Self::VoiceProfile(..) | Self::Remembered(_) => locale.text("saved-voice"),
            Self::MeetingCue(_) => locale.text("meeting-tile"),
        }
    }
}

fn suggested_name(
    profile: Option<&VoiceSuggestion>,
    remembered: Option<&str>,
    tile: Option<TileCue<'_>>,
) -> Option<NameSuggestion> {
    if let Some(person) = profile {
        return Some(NameSuggestion::VoiceProfile(
            person.person_id.clone(),
            person.person_name.clone(),
        ));
    }
    if let Some(name) = remembered {
        return Some(NameSuggestion::Remembered(name.to_owned()));
    }
    tile.filter(|cue| cue.kind == TileKind::Individual)
        .map(|cue| NameSuggestion::MeetingCue(cue.name.to_owned()))
}

#[derive(Clone)]
enum VoiceDeletion {
    Sample { person: String, sample: String },
    Person { person: String },
    All,
}

enum VoiceDeletionResult {
    Updated(VoiceRegistry),
    All(PurgeOutcome),
}

#[derive(Default)]
struct PurgeOutcome {
    registry: Option<VoiceRegistry>,
    profile_error: Option<String>,
    library_scanned: bool,
    sessions_touched: usize,
    failures: Vec<(String, String)>,
}

impl PurgeOutcome {
    fn status(&self, locale: Language) -> String {
        let profiles = match &self.profile_error {
            Some(error) => locale.message(
                "saved-voice-samples-could-not-be-fully",
                &[("error", (error).to_string())],
            ),
            None => locale
                .text("saved-voice-samples-were-cleared-from-this")
                .to_owned(),
        };
        let library = if !self.library_scanned {
            locale
                .text("no-local-library-was-open-so-notebook")
                .to_owned()
        } else if self.failures.is_empty() && self.sessions_touched == 0 {
            locale.text("no-derived-voice-data-was-found-in").to_owned()
        } else if self.failures.is_empty() {
            locale.message(
                "derived-voice-data-was-cleared-from-local",
                &[("value1", (self.sessions_touched).to_string())],
            )
        } else {
            let (id, error) = &self.failures[0];
            locale.message(
                "derived-voice-data-was-updated-in-local",
                &[
                    ("value1", (self.sessions_touched).to_string()),
                    ("value2", (self.failures.len()).to_string()),
                    ("id", (id).to_string()),
                    ("error", (error).to_string()),
                ],
            )
        };
        format!("{profiles} {library}")
    }
}

#[derive(PartialEq, Eq)]
struct VoiceAudio {
    path: PathBuf,
    ranges: Vec<TimeRange>,
}

struct ReviewSaved {
    change: TextChange,
    voice_saved: bool,
}

impl VoiceReview {
    pub(super) fn enrolling(&self) -> bool {
        self.enrollment.is_some()
    }

    pub(super) fn cancel_enrollment(&self) {
        if let Some(task) = &self.enrollment {
            task.store(true, Ordering::Release);
        }
    }

    pub fn reset_notebook(&mut self) {
        self.cancel_suggestions();
        self.editor = None;
    }

    pub fn cancel_suggestions(&mut self) {
        if let Some(task) = self.matching.take() {
            task.store(true, Ordering::Release);
        }
        self.checked = false;
        self.suggestions.clear();
    }
}

impl Drop for VoiceReview {
    fn drop(&mut self) {
        self.cancel_suggestions();
        self.cancel_enrollment();
    }
}

impl Reader {
    pub(crate) fn focus_voice_editor(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.speakers.review.editor
            && std::mem::take(&mut editor.needs_focus)
        {
            use gpui::Focusable;
            window.focus(&editor.input.focus_handle(cx), cx);
        }
    }

    pub(super) fn editing_voice(&self, key: &str) -> bool {
        self.speakers
            .review
            .editor
            .as_ref()
            .and_then(|e| e.row.cluster_key.as_deref())
            == Some(key)
    }

    pub(crate) fn enter_people(&mut self, cx: &mut Context<Self>) {
        self.speakers.open = true;
        self.find_saved_voices(cx);
        self.check_voice_evaluation(cx);
    }

    pub(crate) fn leave_people(&mut self) {
        self.speakers.open = false;
        if let Some(playback) = &mut self.playback {
            playback.stop_speaker_sample();
        }
        self.speakers.review.cancel_suggestions();
        if self.speakers.review.enrollment.is_none() {
            self.speakers.review.editor = None;
        }
    }

    pub(super) fn render_voice_review_action(
        &self,
        index: usize,
        key: &str,
        row: &TranscriptRow,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        let anonymous = anonymous_speaker(row).is_some() && row.speaker_participant_id.is_none();
        let cues = self.notebook.as_ref().map(|book| &book.meeting_cues);
        let tile = cues.and_then(|cues| cues.tile(key));
        let proposal = if anonymous && self.speakers.review.matching.is_none() {
            suggested_name(
                self.speakers.review.suggestions.get(key),
                cues.and_then(|c| c.remembered(key)),
                tile,
            )
        } else {
            None
        };
        if let Some(suggestion) = &proposal {
            let name = suggestion.name().to_owned();
            let selected = row.clone();
            let source = suggestion.source(locale);
            let label = locale.message(
                "use",
                &[
                    ("name", (name).to_string()),
                    ("source", (source).to_string()),
                ],
            );
            actions = actions.child(crate::workspace::primary(
                ("speaker-review-suggestion", index),
                label,
                move |reader, cx| {
                    reader.persist_voice_name(selected.clone(), name.clone(), None, false, cx)
                },
                cx,
            ));
        }
        let selected = row.clone();
        let edit_label = if anonymous && proposal.is_none() {
            locale.text("name-speaker")
        } else {
            locale.text("edit-name")
        };
        actions = actions.child(button(
            ("speaker-review-name", index),
            edit_label.into(),
            move |reader, cx| reader.edit_detected_voice(selected.clone(), proposal.clone(), cx),
            cx,
        ));
        if let Some(tile) = tile.filter(|_| anonymous) {
            let shared = tile.kind != TileKind::Individual;
            if shared {
                let explanation = locale.message(
                    "shared-device-listen-to-identify-this-voice",
                    &[("value1", (tile.name).to_string())],
                );
                actions = actions.child(
                    div()
                        .text_sm()
                        .text_color(colors(cx).muted)
                        .child(explanation),
                );
            }
            if matches!(tile.kind, TileKind::Individual | TileKind::MarkedShared) {
                let name = tile.name.to_owned();
                let label = if shared {
                    locale.text("undo-shared-device")
                } else {
                    locale.text("shared-room-or-account")
                };
                actions = actions.child(crate::secondary_button(
                    ("speaker-review-shared", index),
                    label.into(),
                    move |reader, cx| reader.mark_shared_tile(name.clone(), !shared, cx),
                    cx,
                ));
            }
        }
        actions
    }

    fn mark_shared_tile(&mut self, name: String, shared: bool, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() {
            return;
        }
        let Some(notebook) = self.speaker_notebook() else {
            return;
        };
        let visible = notebook.clone();
        let locale = language(cx);
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    speaker_hints::set_shared_tile(&notebook.path, &name, shared)?;
                    Notebook::open_version(&notebook.path, &notebook.version)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if reader.speaker_notebook().as_ref() == Some(&visible) {
                    match result {
                        Ok(book) => {
                            reader.notebook = Some(book);
                            reader.speakers.review.editor = None;
                            reader.status = if shared {
                                locale.text("marked-as-shared-for-this-meeting")
                            } else {
                                locale.text("shared-device-preference-removed")
                            }
                            .into();
                        }
                        Err(error) => {
                            reader.status = locale.message(
                                "could-not-update-the-meeting-tile",
                                &[("error", (error).to_string())],
                            )
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_voice_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let panel = div().flex().flex_col().gap_2();
        let Some(editor) = &self.speakers.review.editor else {
            return panel;
        };
        let recording_has_voice = self.notebook.as_ref().is_some_and(|book| {
            editor
                .row
                .cluster_key
                .as_deref()
                .is_some_and(|key| voice_audio(book, key).is_some())
        });
        if self.speakers.review.enrollment.is_some() {
            return panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(locale.text("reviewing-the-selected-voice"))
                    .child(button(
                        "cancel-voice-enrollment",
                        locale.text("cancel").into(),
                        |reader, cx| {
                            if let Some(cancelled) = &reader.speakers.review.enrollment {
                                cancelled.store(true, Ordering::Release);
                                cx.notify();
                            }
                        },
                        cx,
                    )),
            );
        }
        panel
            .bg(colors(cx).surface)
            .p_3()
            .rounded_md()
            .child(editor.input.clone())
            .when(editor.person.is_some(), |panel| {
                panel.child(
                    div()
                        .text_sm()
                        .child(locale.text("review-the-suggested-name-before-applying-it")),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when(recording_has_voice, |row| {
                        row.child(button(
                            "voice-remember-toggle",
                            if editor.remember {
                                locale.text("remember-this-voice")
                            } else {
                                locale.text("review-remember-this-voice")
                            }
                            .into(),
                            |reader, cx| {
                                if let Some(editor) = &mut reader.speakers.review.editor {
                                    editor.remember = !editor.remember;
                                    cx.notify();
                                }
                            },
                            cx,
                        ))
                    })
                    .child(button(
                        "save-speaker-name",
                        if editor.remember {
                            locale.text("save-name-and-voice")
                        } else {
                            locale.text("save-speaker-name")
                        }
                        .into(),
                        Reader::save_detected_voice,
                        cx,
                    ))
                    .child(button(
                        "cancel-speaker-name",
                        locale.text("cancel").into(),
                        |reader, cx| {
                            reader.speakers.review.editor = None;
                            cx.notify();
                        },
                        cx,
                    )),
            )
    }

    fn edit_detected_voice(
        &mut self,
        row: TranscriptRow,
        suggestion: Option<NameSuggestion>,
        cx: &mut Context<Self>,
    ) {
        if self.loading || self.editing_notebook() || self.speakers.review.deletion.is_some() {
            return;
        }
        let (initial, person) = match suggestion {
            Some(NameSuggestion::VoiceProfile(id, name)) => (name.clone(), Some((id, name))),
            Some(NameSuggestion::MeetingCue(name) | NameSuggestion::Remembered(name)) => {
                (name, None)
            }
            None if anonymous_speaker(&row).is_some() => (String::new(), None),
            None => (row.label.clone(), None),
        };
        let input = cx.new(|cx| {
            TextEntry::with_value(
                cx.focus_handle(),
                language(cx).text("speaker-name"),
                initial,
            )
        });
        self.speakers.review.editor = Some(VoiceEditor {
            needs_focus: true,
            row,
            input,
            person,
            remember: false,
        });
        cx.notify();
    }

    fn save_detected_voice(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.speakers.review.editor else {
            return;
        };
        let name = editor.input.read(cx).value().trim().to_owned();
        let person = editor
            .person
            .as_ref()
            .and_then(|(id, suggested)| (*suggested == name).then(|| id.clone()));
        self.persist_voice_name(editor.row.clone(), name, person, editor.remember, cx);
    }

    fn persist_voice_name(
        &mut self,
        row: TranscriptRow,
        name: String,
        person: Option<String>,
        remember: bool,
        cx: &mut Context<Self>,
    ) {
        if self.loading || self.editing_notebook() || self.speakers.review.deletion.is_some() {
            return;
        }
        let Some(notebook) = self.speaker_notebook() else {
            return;
        };
        let locale = language(cx);
        if name.trim().is_empty()
            || name.encode_utf16().count() > 200
            || name.chars().any(char::is_control)
        {
            self.status = locale.text("enter-a-speaker-name-of-1-to").into();
            cx.notify();
            return;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        self.speakers.review.enrollment = Some(Arc::clone(&cancelled));
        self.loading = true;
        self.status.clear();
        cx.notify();
        let visible = notebook.clone();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    save_review(
                        &notebook,
                        &row,
                        &name,
                        person.as_deref(),
                        remember,
                        &cancelled,
                    )
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                reader.speakers.review.enrollment = None;
                match result {
                    Ok(saved) => {
                        if reader.speaker_notebook().as_ref() == Some(&visible) {
                            reader.notebook = Some(saved.change.notebook);
                            reader.speakers.review.editor = None;
                            reader.speakers.review.cancel_suggestions();
                            reader.speakers.qualification.reset_review();
                            reader.find_saved_voices(cx);
                            if saved.voice_saved {
                                reader.check_voice_evaluation(cx);
                            }
                        }
                        reader.status = if saved.voice_saved {
                            locale.text("speaker-name-and-voice-saved-on-this")
                        } else {
                            locale.text("speaker-name-saved")
                        }
                        .into();
                        if let Some(warning) = saved.change.warning {
                            reader.status.push(' ');
                            reader.status.push_str(&warning);
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        reader.status = locale.text("speaker-review-cancelled").into();
                    }
                    Err(error) => {
                        reader.status = locale.message(
                            "could-not-save-this-speaker",
                            &[("error", (error).to_string())],
                        );
                    }
                }
                reader.continue_speaker_detection(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn saved_voice_cue(&self, row: &TranscriptRow) -> Option<&str> {
        let key = row.cluster_key.as_ref()?;
        self.speakers
            .review
            .suggestions
            .get(key)
            .map(|p| p.person_name.as_str())
    }

    fn showing_voice_cues(&self) -> bool {
        self.speakers.open || self.notebook_tab == crate::workspace::NotebookTab::Transcript
    }

    pub(crate) fn find_saved_voices(&mut self, cx: &mut Context<Self>) {
        self.search_saved_voices(VoiceScope::Automatic, cx);
    }

    pub(super) fn render_voice_search(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let mut row = div().flex().flex_wrap().gap_2().items_center();
        if self.speakers.review.matching.is_some() {
            let progress = locale.text("review-checking-saved-voices");
            row = row
                .child(
                    div()
                        .id("voice-search-progress")
                        .role(Role::Status)
                        .aria_label(progress)
                        .child(progress),
                )
                .child(button(
                    "cancel-voice-search",
                    locale.text("cancel-voice-search").into(),
                    |reader, cx| {
                        reader.speakers.review.cancel_suggestions();
                        cx.notify();
                    },
                    cx,
                ));
        } else if self.speakers.options
            && !self.recording.busy_with_audio()
            && !self.speaker_detection_running()
        {
            row = row.child(button(
                "search-all-voices",
                locale.text("search-all-saved-voices").into(),
                |reader, cx| {
                    reader.speakers.review.cancel_suggestions();
                    reader.search_saved_voices(VoiceScope::All, cx);
                },
                cx,
            ));
        }
        row
    }

    fn search_saved_voices(&mut self, scope: VoiceScope, cx: &mut Context<Self>) {
        if !self.showing_voice_cues()
            || self.speakers.review.checked
            || self.speakers.review.matching.is_some()
            || self.recording.busy_with_audio()
            || self.speaker_detection_running()
        {
            return;
        }
        let Some(notebook) = self.speaker_notebook() else {
            return;
        };
        if self.notebook.as_ref().is_none_or(|book| {
            !book
                .transcript
                .iter()
                .any(|row| anonymous_speaker(row).is_some())
        }) {
            return;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        self.speakers.review.matching = Some(Arc::clone(&cancelled));
        if scope == VoiceScope::All {
            self.status.clear();
        }
        cx.notify();
        let worker_cancelled = Arc::clone(&cancelled);
        let visible = notebook.clone();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { suggestions(&notebook, scope, &worker_cancelled) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let review = &reader.speakers.review;
                if review
                    .matching
                    .as_ref()
                    .is_none_or(|running| !Arc::ptr_eq(running, &cancelled))
                {
                    return;
                }
                reader.speakers.review.matching = None;
                if reader.showing_voice_cues()
                    && reader.speaker_notebook().as_ref() == Some(&visible)
                {
                    reader.speakers.review.checked = true;
                    let locale = language(cx);
                    match result {
                        Ok(result) => {
                            if result.is_empty() && scope == VoiceScope::All {
                                reader.status =
                                    locale.text("no-possible-matches-in-saved-voices").into();
                            }
                            reader.speakers.review.suggestions = result;
                        }
                        Err(error) if scope == VoiceScope::All => {
                            reader.status = locale.message(
                                "could-not-search-saved-voices",
                                &[("error", (error).to_string())],
                            );
                        }
                        Err(_) => {}
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn render_voice_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let mut panel = div().flex().flex_col().gap_3();
        if let Some(review) = &self.speakers.review.backfill {
            return panel.child(review.render(self.speakers.review.enrollment.is_some(), cx));
        }
        if !self.loading && self.speakers.review.deletion.is_none() {
            panel = panel.child(button(
                "scan-local-voice-samples",
                locale.text("scan-recordings-for-known-voices").into(),
                Reader::start_voice_backfill,
                cx,
            ));
        }
        let Some(registry) = &self.speakers.review.profiles else {
            return panel.child(div().flex().child(button(
                "manage-voice-profiles",
                locale.text("manage-saved-voices").into(),
                Reader::open_voice_settings,
                cx,
            )));
        };
        panel = panel.child(
            div()
                .text_sm()
                .child(locale.text("saved-voices-are-stored-on-this-computer")),
        );
        if let Some(deletion) = &self.speakers.review.deletion {
            let confirmation_label = match deletion {
                VoiceDeletion::Sample { .. } => locale.text("delete-this-sample"),
                VoiceDeletion::Person { .. } => locale.text("delete-this-saved-voice"),
                VoiceDeletion::All => locale.text("forget-all-voice-data"),
            };
            let mut confirmation = div().flex().flex_col().gap_2();
            if matches!(deletion, VoiceDeletion::All) {
                confirmation = confirmation.child(div().text_sm().child(
                    if self.local_voice_cleanup_root().is_some() {
                        locale.text("this-clears-saved-voice-samples-on-this")
                    } else {
                        locale.text("review-this-clears-saved-voice-samples-on-this")
                    },
                ));
            }
            return panel.child(
                confirmation.child(
                    crate::controls::action_row()
                        .child(button(
                            "confirm-forget-voices",
                            confirmation_label.into(),
                            Reader::forget_saved_voices,
                            cx,
                        ))
                        .child(button(
                            "cancel-forget-voices",
                            locale.text("cancel").into(),
                            |reader, cx| {
                                reader.speakers.review.deletion = None;
                                cx.notify();
                            },
                            cx,
                        )),
                ),
            );
        }
        let mut any = false;
        for (index, person) in registry
            .people
            .iter()
            .filter(|person| !person.voiceprint.is_empty())
            .enumerate()
        {
            any = true;
            let id = person.id.clone();
            let name = &person.name;
            let mut list = div()
                .flex()
                .flex_col()
                .gap_2()
                .bg(colors(cx).surface)
                .p_3()
                .rounded_md()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(name.clone()),
                        )
                        .child(button(
                            ("forget-person-voices", index),
                            locale.text("forget-this-voice").into(),
                            move |reader, cx| {
                                reader.request_voice_deletion(
                                    VoiceDeletion::Person { person: id.clone() },
                                    cx,
                                )
                            },
                            cx,
                        )),
                );
            for (sample, enrollment) in person.voiceprint.iter().enumerate() {
                let selection = VoiceDeletion::Sample {
                    person: person.id.clone(),
                    sample: enrollment.id.clone(),
                };
                let date = enrollment
                    .enrolled_at_utc
                    .chars()
                    .take(10)
                    .collect::<String>();
                list = list.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div().flex_1().text_sm().text_color(colors(cx).muted).child(
                                locale.message("voice-sample", &[("date", (date).to_string())]),
                            ),
                        )
                        .child(crate::secondary_button(
                            ("forget-voice-sample", index * 100 + sample),
                            locale.text("delete-sample").into(),
                            move |reader, cx| reader.request_voice_deletion(selection.clone(), cx),
                            cx,
                        )),
                );
            }
            panel = panel.child(list);
        }
        panel.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when(!any, |row| row.child(locale.text("no-saved-voices")))
                .child(button(
                    "forget-all-voices",
                    locale.text("forget-all-voice-data").into(),
                    |reader, cx| reader.request_voice_deletion(VoiceDeletion::All, cx),
                    cx,
                )),
        )
    }

    pub(crate) fn open_voice_settings(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async { profile_store()?.load() }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(registry) => {
                        reader.speakers.review.profiles = Some(registry);
                    }
                    Err(error) => {
                        reader.status = language(cx).message(
                            "could-not-open-saved-voices",
                            &[("error", (error).to_string())],
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn local_voice_cleanup_root(&self) -> Option<PathBuf> {
        if self.library.is_some() || self.snapshot.is_some() || self.shared_revision.is_some() {
            return None;
        }
        self.local_recordings_path()
    }

    fn request_voice_deletion(&mut self, deletion: VoiceDeletion, cx: &mut Context<Self>) {
        if self.loading || self.speakers.review.enrollment.is_some() {
            return;
        }
        self.speakers.review.deletion = Some(deletion);
        cx.notify();
    }

    fn forget_saved_voices(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.speakers.review.enrollment.is_some() {
            return;
        }
        let Some(deletion) = self.speakers.review.deletion.take() else {
            return;
        };
        self.speakers.review.cancel_suggestions();
        let local_library = if matches!(&deletion, VoiceDeletion::All) {
            self.local_voice_cleanup_root()
        } else {
            None
        };
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result: Result<VoiceDeletionResult, io::Error> = cx
                .background_spawn(async move {
                    match deletion {
                        VoiceDeletion::Sample { person, sample } => {
                            let store = profile_store()?;
                            store.forget(&person, Some(&sample))?;
                            Ok(VoiceDeletionResult::Updated(store.load()?))
                        }
                        VoiceDeletion::Person { person } => {
                            let store = profile_store()?;
                            store.forget(&person, None)?;
                            Ok(VoiceDeletionResult::Updated(store.load()?))
                        }
                        VoiceDeletion::All => {
                            let mut outcome = PurgeOutcome {
                                library_scanned: local_library.is_some(),
                                ..PurgeOutcome::default()
                            };
                            if let Some(root) = local_library {
                                match SpeakerAnalysis::purge_local_library_voice_data(&root) {
                                    Ok((touched, failures)) => {
                                        outcome.sessions_touched = touched;
                                        outcome.failures = failures;
                                    }
                                    Err(error) => outcome
                                        .failures
                                        .push(("local library".to_owned(), error.to_string())),
                                }
                            }
                            match profile_store() {
                                Ok(store) => match store.purge() {
                                    Ok(()) => match store.load() {
                                        Ok(registry) => outcome.registry = Some(registry),
                                        Err(error) => {
                                            outcome.profile_error = Some(error.to_string())
                                        }
                                    },
                                    Err(error) => outcome.profile_error = Some(error.to_string()),
                                },
                                Err(error) => outcome.profile_error = Some(error.to_string()),
                            }
                            Ok(VoiceDeletionResult::All(outcome))
                        }
                    }
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                let locale = language(cx);
                match result {
                    Ok(VoiceDeletionResult::Updated(registry)) => {
                        reader.speakers.review.profiles = Some(registry);
                        reader.speakers.qualification.reset_review();
                        reader.check_voice_evaluation(cx);
                        reader.status = locale.text("voice-data-deleted").into();
                    }
                    Ok(VoiceDeletionResult::All(outcome)) => {
                        let status = outcome.status(locale);
                        reader.speakers.review.profiles = outcome.registry;
                        reader.speakers.review.cancel_suggestions();
                        reader.speakers.qualification.reset_review();
                        reader.status = status;
                    }
                    Err(error) => {
                        reader.status = locale.message(
                            "could-not-delete-the-voice-data",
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

fn save_review(
    notebook: &SpeakerNotebook,
    row: &TranscriptRow,
    name: &str,
    person: Option<&str>,
    remember: bool,
    cancelled: &AtomicBool,
) -> io::Result<ReviewSaved> {
    let path = &notebook.path;
    let version = &notebook.version;
    let key = row
        .cluster_key
        .as_deref()
        .ok_or_else(|| io::Error::other("Choose a detected speaker."))?;
    let enrollment = if remember {
        let book = Notebook::open_version(path, version)?;
        let audio = voice_audio(&book, key)
            .ok_or_else(|| io::Error::other("No retained audio is available for this voice."))?;
        let source_path = confined_audio(path, &audio.path)?;
        let before = source_path.metadata()?;
        let vector =
            LocalSpeakers::discover()?.embed(&source_path, audio.ranges.clone(), cancelled)?;
        let current = Notebook::open_version(path, version)?;
        let same_recording = audio
            .path
            .canonicalize()
            .is_ok_and(|path| path == source_path)
            && source_path.metadata().is_ok_and(|current| {
                current.len() == before.len() && current.modified().ok() == before.modified().ok()
            });
        if voice_audio(&current, key).as_ref() != Some(&audio) || !same_recording {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "The selected voice changed while the sample was being extracted.",
            ));
        }
        Some((
            profile_store()?,
            VoiceSampleSource {
                session_id: book.id,
                cluster_key: key.to_owned(),
            },
            vector,
        ))
    } else {
        None
    };
    if cancelled.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Speaker review was cancelled.",
        ));
    }
    let mut change = rename_speaker_cluster(path, version, row, name)?;
    let mut voice_saved = false;
    if let Some((store, source, vector)) = enrollment {
        match store.enroll(name, person, &source, vector) {
            Ok(_) => voice_saved = true,
            Err(error) => add_warning(
                &mut change,
                format!("Could not save the voice sample. {error}"),
            ),
        }
    }
    update_summary(&mut change, path, version);
    Ok(ReviewSaved {
        change,
        voice_saved,
    })
}

fn suggestions(
    notebook: &SpeakerNotebook,
    scope: VoiceScope,
    cancelled: &AtomicBool,
) -> io::Result<BTreeMap<String, VoiceSuggestion>> {
    let mut registry = profile_store()?.load()?;
    let book = Notebook::open_version(&notebook.path, &notebook.version)?;
    if scope == VoiceScope::Automatic && !book.matter_ids.is_empty() {
        let roster = session_library(&notebook.path)
            .map(|root| collections(root, &book.matter_ids))
            .unwrap_or_default()
            .into_iter()
            .flat_map(|collection| collection.roster);
        let ids = roster_voice_ids(roster, &registry);
        registry.people.retain(|person| ids.contains(&person.id));
    }
    if registry
        .people
        .iter()
        .all(|person| person.voiceprint.is_empty())
    {
        return Ok(BTreeMap::new());
    }
    let mut by_audio: BTreeMap<PathBuf, BTreeMap<String, Vec<TimeRange>>> = BTreeMap::new();
    for (key, row) in displayed_speakers(&book) {
        if anonymous_speaker(row).is_some()
            && let Some(audio) = voice_audio(&book, key)
        {
            by_audio
                .entry(audio.path)
                .or_default()
                .insert(key.to_owned(), audio.ranges);
        }
    }
    let mut matches = BTreeMap::new();
    if !by_audio.is_empty() {
        let runtime = LocalSpeakers::discover()?;
        for (audio, ranges) in by_audio {
            let audio = confined_audio(&notebook.path, &audio)?;
            let mut samples = BTreeMap::new();
            let mut groups = Vec::new();
            for (key, ranges) in ranges {
                let mut ids = Vec::new();
                for part in voice_windows(ranges) {
                    let id = samples.len().to_string();
                    samples.insert(id.clone(), part);
                    ids.push(id);
                }
                groups.push((key, ids));
            }
            if samples.is_empty() {
                continue;
            }
            let vectors = runtime.embed_many(&audio, samples, cancelled)?;
            for (cluster, ids) in groups {
                let votes = ids
                    .iter()
                    .map(|id| vectors.get(id).and_then(|v| registry.suggest(v)))
                    .collect::<Vec<_>>();
                let broad_search = scope == VoiceScope::Automatic && book.matter_ids.is_empty();
                if let Some(person) = agreed_voice(votes, broad_search) {
                    matches.insert(cluster, person);
                }
            }
        }
    }
    Ok(matches)
}

// The helper reads up to 30 seconds per sample. On long recordings,
// compare early, middle and late speech rather than relying on the opening.
fn voice_windows(mut ranges: Vec<TimeRange>) -> Vec<Vec<TimeRange>> {
    ranges.sort_by_key(|r| r.start_ms);
    let duration = |s: &[TimeRange]| {
        s.iter()
            .map(|r| r.end_ms.saturating_sub(r.start_ms))
            .sum::<u64>()
    };
    if duration(&ranges) < 3_000 {
        return vec![];
    }
    let third = ranges.len() / 3;
    let parts = [
        &ranges[..third],
        &ranges[third..2 * third],
        &ranges[2 * third..],
    ];
    if parts.iter().all(|p| duration(p) >= 8_000) {
        parts.into_iter().map(|p| p.to_vec()).collect()
    } else {
        vec![ranges]
    }
}

fn agreed_voice(votes: Vec<Option<VoiceSuggestion>>, broad: bool) -> Option<VoiceSuggestion> {
    let required = votes.len() / 2 + 1;
    let mut matched = votes.into_iter().flatten().collect::<Vec<_>>();
    let first = matched.first()?;
    if matched.iter().any(|v| v.person_id != first.person_id) {
        return None;
    }
    if broad {
        matched.retain(|v| v.score >= 0.80);
    }
    (matched.len() >= required).then(|| matched.remove(0))
}

fn roster_voice_ids(
    roster: impl IntoIterator<Item = MatterRosterMember>,
    registry: &VoiceRegistry,
) -> HashSet<String> {
    roster
        .into_iter()
        .filter_map(|member| {
            if let Some(id) = member.person_id {
                // An explicit ID is authoritative even when that profile was removed.
                Some(id)
            } else {
                unique_profile_named(registry, member.name.trim()).map(|person| person.id.clone())
            }
        })
        .collect()
}

fn unique_profile_named<'a>(registry: &'a VoiceRegistry, name: &str) -> Option<&'a VoicePerson> {
    if name.is_empty() {
        return None;
    }
    let mut matches = registry.people.iter().filter(|person| person.name == name);
    let person = matches.next()?;
    matches.next().is_none().then_some(person)
}

pub(super) fn confined_audio(session: &Path, path: &Path) -> io::Result<PathBuf> {
    let path = path.canonicalize()?;
    if !path.starts_with(session.canonicalize()?) || !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The retained audio is outside this notebook.",
        ));
    }
    Ok(path)
}

pub(super) fn voice_track<'a>(book: &'a Notebook, source: &str) -> Option<&'a PathBuf> {
    let stem = match source {
        "Local" => "local",
        "Remote" => "remote",
        _ => return None,
    };
    book.audio
        .iter()
        .find(|file| file.file_stem().is_some_and(|name| name == stem))
}

fn voice_audio(book: &Notebook, key: &str) -> Option<VoiceAudio> {
    let (source, _) = key.split_once(':')?;
    let path = voice_track(book, source)?;
    if let Some(times) = book.voice_ranges.get(key) {
        let ranges = times
            .iter()
            .filter(|[start, end]| start < end)
            .map(|&[start_ms, end_ms]| TimeRange { start_ms, end_ms })
            .collect::<Vec<_>>();
        // Prefer sustained turns without other speakers or microphone bleed.
        let mut other = book
            .voice_ranges
            .iter()
            .filter(|(k, _)| k.as_str() != key)
            .flat_map(|(_, times)| times.iter().copied())
            .collect::<Vec<_>>();
        other.sort_unstable();
        let mut until = 0;
        for r in &mut other {
            until = until.max(r[1]);
            r[1] = until;
        }
        let clean = ranges
            .iter()
            .copied()
            .filter(|r| {
                let at = other.partition_point(|x| x[0] < r.end_ms);
                r.end_ms - r.start_ms >= 2_000 && (at == 0 || other[at - 1][1] <= r.start_ms)
            })
            .collect::<Vec<_>>();
        let ranges = if clean.iter().map(|r| r.end_ms - r.start_ms).sum::<u64>() >= 10_000 {
            clean
        } else {
            ranges
        };
        if !ranges.is_empty() {
            return Some(VoiceAudio {
                path: path.clone(),
                ranges,
            });
        }
    }
    let ranges: Vec<_> = book
        .transcript
        .iter()
        .filter(|row| {
            !row.marker
                && row.speaker_participant_id.is_none()
                && row.source == source
                && row.end_ms > row.start_ms
                && row.cluster_key.as_deref() == Some(key)
        })
        .map(|row| TimeRange {
            start_ms: row.start_ms,
            end_ms: row.end_ms,
        })
        .collect();
    (!ranges.is_empty()).then(|| VoiceAudio {
        path: path.clone(),
        ranges,
    })
}

pub(super) fn profile_store() -> io::Result<VoiceProfileStore> {
    profile_path().map(VoiceProfileStore::new)
}

pub(crate) fn profile_path() -> io::Result<PathBuf> {
    preference_file()
        .as_deref()
        .and_then(Path::parent)
        .map(|directory| directory.join("people/people.json"))
        .ok_or_else(|| io::Error::other("Could not locate the local voice profile directory."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn voice_windows_require_consistent_evidence() {
        let spans = (0..12)
            .map(|i| TimeRange {
                start_ms: i * 3000,
                end_ms: i * 3000 + 2100,
            })
            .collect();
        assert_eq!(voice_windows(spans).len(), 3);
        assert!(
            voice_windows(vec![TimeRange {
                start_ms: 0,
                end_ms: 1000
            }])
            .is_empty()
        );
        let vote = |name: &str, score| {
            Some(VoiceSuggestion {
                person_id: name.into(),
                person_name: name.into(),
                score,
            })
        };
        assert!(agreed_voice(vec![vote("A", 0.9), None, vote("A", 0.83)], true).is_some());
        assert!(
            agreed_voice(vec![vote("A", 0.9), vote("B", 0.7), vote("A", 0.83)], true).is_none()
        );
        assert!(agreed_voice(vec![vote("A", 0.9), None, vote("A", 0.6)], true).is_none());
    }

    #[test]
    fn personal_voice_evidence_has_priority_and_shared_accounts_have_no_personal_proposal() {
        let saved = VoiceSuggestion {
            person_id: "voice".into(),
            person_name: "Amal".into(),
            score: 0.91,
        };
        for kind in [
            TileKind::Room,
            TileKind::MarkedShared,
            TileKind::SeveralVoices,
            TileKind::Individual,
        ] {
            let tile = Some(TileCue {
                name: "Clara",
                kind,
            });
            assert_eq!(
                suggested_name(Some(&saved), Some("Iris"), tile)
                    .unwrap()
                    .name(),
                "Amal"
            );
            assert_eq!(
                suggested_name(None, Some("Iris"), tile).unwrap().name(),
                "Iris"
            );
            assert_eq!(
                suggested_name(None, None, tile)
                    .as_ref()
                    .map(NameSuggestion::name),
                (kind == TileKind::Individual).then_some("Clara")
            );
        }
    }

    #[test]
    fn default_voice_pool_respects_person_links_and_rejects_ambiguous_names() {
        let registry: VoiceRegistry = serde_json::from_value(json!({"people": [
            {"id":"morgan","name":"Morgan"}, {"id":"sam","name":"Sam"},
            {"id":"sam-2","name":"Sam"}, {"id":"jules","name":"Jules"},
            {"id":"unrelated","name":"Paul"}
        ]}))
        .unwrap();
        let member = |name: &str, id: Option<&str>| MatterRosterMember {
            name: name.into(),
            person_id: id.map(str::to_owned),
            ..Default::default()
        };
        let ids = roster_voice_ids(
            [
                member("Sam", Some("sam-2")),
                member("Sam", None),
                member(" Morgan ", None),
                member("Jules", Some("missing")),
            ],
            &registry,
        );
        let candidates: Vec<_> = registry
            .people
            .iter()
            .filter(|person| ids.contains(&person.id))
            .map(|person| person.id.as_str())
            .collect();
        assert_eq!(candidates, ["morgan", "sam-2"]);
    }
}
