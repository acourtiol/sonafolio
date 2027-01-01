#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod agenda;
#[cfg(all(windows, target_arch = "x86_64"))]
mod amd_driver;
mod app_updates;
mod appearance;
mod assistant;
mod assistant_queue;
mod chat;
mod chrome_setup;
mod collection_export;
mod collections;
mod companion;
mod controls;
mod credential_store;
#[cfg(all(windows, target_arch = "x86_64"))]
mod cuda_driver;
mod diagnostics;
mod drive;
mod export_dialog;
mod knowledge;
mod launch_login;
mod library_catalog;
mod library_tools;
mod live_speakers;
mod local_identity;
mod local_library;
mod local_review;
mod localization;
mod mcp_settings;
mod meeting_advisories;
mod meeting_mute;
mod menus;
mod microphone_test;
mod model_guide;
mod model_library;
mod notebook_actions;
mod notebook_extras;
mod notifications;
mod onboarding;
mod permissions;
mod playback;
mod power_bridge;
mod preferences;
mod projection_maintenance;
mod recording;
mod recording_indicator;
mod recording_indicator_native;
mod recording_links;
mod reminders;
mod runtime_setup;
mod runtime_updates;
mod semantic_search;
mod session_details;
mod settings;
mod sharing;
mod slide_recognition;
mod slides;
mod speakers;
mod speech_engines;
mod spelling;
mod status_tray;
mod summary_list;
mod system_power;
mod system_trash;
mod teams_slides;
mod text_entry;
mod transcript_import;
mod transcript_tools;
mod trash_dialog;
mod tray_integration;
mod typography;
mod vocabulary_editor;
mod window_privacy;
mod workspace;

use appearance::{AppearanceSettings, colors, language};
use gpui::{
    AccessibleAction, App, Bounds, Context, FocusHandle, KeyBinding, ListAlignment, ListState,
    PathPromptOptions, Role, Subscription, Window, WindowBounds, WindowOptions, actions, div, list,
    prelude::*, px, size,
};
use sonafolio_library_sync::SessionRevision;
use sonafolio_notebook::{
    Notebook,
    exports::{ExportOptions, TimestampStyle},
};
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::TempDir;

actions!(
    notebook,
    [
        Open,
        PlayPause,
        Previous,
        Next,
        Tab,
        BackTab,
        SaveCorrection,
        RunLibrarySearch,
        AskSelectedDocumentPages,
        SaveDetails,
        SubmitQuestion,
        SaveCollection,
        ToggleTranscript,
        ToggleRail,
        PauseCapture,
        OpenTranscriptFind,
        NextTranscriptMatch,
        CloseTranscriptFind,
        CopyTranscriptText,
        CopyTranscriptCitation,
        ToggleRecordingMicrophone
    ]
);

#[cfg(target_os = "macos")]
actions!(notebook, [HideSonafolio]);

struct Reader {
    menu_state: Option<menus::MenuState>,
    #[cfg(windows)]
    native_menu: Option<menus::NativeMenu>,
    #[cfg(windows)]
    native_menu_failure: Option<menus::MenuState>,
    agenda: agenda::Agenda,
    reminders: reminders::Reminders,
    appearance: AppearanceSettings,
    notebook_tab: workspace::NotebookTab,
    series_templates: std::collections::BTreeMap<String, String>,
    recap_selection: Option<notebook_extras::DraftSelection>,
    recap_source: Option<usize>,
    focus_source: Option<FocusHandle>,
    overview_preview: Option<workspace::overview::OverviewPreview>,
    notebook_tab_focus: [FocusHandle; 5],
    transcript_options: bool,
    library_options: bool,
    today: bool,
    overview_scroll: gpui::ScrollHandle,
    original_scroll: gpui::ScrollHandle,
    nav_menu_open: bool,
    rail_collapsed: bool,
    exports_open: bool,
    recap_open: bool,
    live_options: bool,
    live_text: bool,
    live_scroll: gpui::ScrollHandle,
    library_scroll: gpui::ScrollHandle,
    meeting_setting: Option<settings::MeetingSetting>,
    setting_focus: gpui::FocusHandle,
    last_setting: usize,
    focus_setting: bool,
    settings_section: settings::Section,
    capture_permissions: bool,
    capture_advanced: bool,
    connections_advanced: bool,
    models_choices_open: bool,
    models_tools_open: bool,
    settings_tab_focus: [FocusHandle; 6],
    settings_scroll: [gpui::ScrollHandle; 6],
    chrome_setup: chrome_setup::ChromeSetup,
    onboarding: Option<onboarding::Onboarding>,
    consent_notice: Option<onboarding::ConsentNotice>,
    settings_open: bool,
    model_library: model_library::ModelLibrary,
    main_window: gpui::AnyWindowHandle,
    exclude_app_windows_from_capture: bool,
    capture_privacy_message: String,
    app_updates: app_updates::AppUpdates,
    runtime_updates: runtime_updates::Manager,
    notifications: notifications::Notifications,
    diagnostics: diagnostics::Diagnostics,
    projection_maintenance: projection_maintenance::ProjectionMaintenance,
    catalog_monitor: Option<library_catalog::Monitor>,
    login_item: launch_login::LoginItem,
    mcp_settings: mcp_settings::McpSettings,
    _observe_appearance: Subscription,
    system_tray: Option<status_tray::StatusTray>,
    system_power: Option<power_bridge::PowerBridge>,
    quit_after_saving: bool,
    notebook: Option<Notebook>,
    playback: Option<playback::Playback>,
    playback_outputs: Option<Vec<(String, rodio::cpal::DeviceId)>>,
    playback_clock: Option<gpui::Task<()>>,
    playback_settings: playback::PlaybackSettings,
    playback_seek: gpui::Entity<text_entry::TextEntry>,
    follow_playback: bool,
    transcript_tools: transcript_tools::TranscriptTools,
    transcript_import: Option<transcript_import::TranscriptImport>,
    selected: usize,
    transcript_timestamps: TimestampStyle,
    list: ListState,
    focus: FocusHandle,
    loading: bool,
    status: String,
    library: Option<SharedLibrary>,
    shared_folder: Option<sharing::SharedFolder>,
    shared_publish: Option<sharing::PublishDialog>,
    snapshot: Option<TempDir>,
    shared_revision: Option<SessionRevision>,
    revision_feedback: Vec<sonafolio_library_sync::RevisionFeedback>,
    revision_feedback_input: gpui::Entity<text_entry::multiline::MultilineTextInput>,
    recording: recording::RecordingPanel,
    microphone_test: microphone_test::MicrophoneTest,
    recording_indicator: recording_indicator::IndicatorSettings,
    companion: companion::Companion,
    recording_links: recording_links::LinkState,
    meeting_advisories: meeting_advisories::MeetingAdvisories,
    meeting_mute: meeting_mute::MeetingMuteReminder,
    speakers: speakers::SpeakerPanel,
    assistant: assistant::AssistantPanel,
    assistant_queue: assistant_queue::AssistantQueue,
    drive: drive::Drive,
    listing_summaries: summary_list::ListingSummaries,
    local_setup: runtime_setup::LocalSetup,
    chat: Option<chat::ChatPanel>,
    export_dialog: Option<export_dialog::ExportDialog>,
    collection_export: collection_export::CollectionExport,
    export_options: ExportOptions,
    export_filename_template: String,
    export_filename_editor: Option<gpui::Entity<text_entry::TextEntry>>,
    local_identity: sonafolio_recorder::LocalIdentity,
    local_identity_editor: Option<local_identity::IdentityEditor>,
    local_path: Option<PathBuf>,
    notes_editor: Option<notebook_actions::NotesEditor>,
    correction_editor: Option<notebook_actions::CorrectionEditor>,
    transcript_batch: Option<notebook_actions::TranscriptBatch>,
    meeting_spelling: Option<spelling::MeetingSpelling>,
    spelling_review: Option<spelling::SpellingReview>,
    details_editor: Option<session_details::DetailsEditor>,
    trash_target: Option<trash_dialog::TrashTarget>,
    local_library: Option<local_library::LocalLibrary>,
    library_filter_input: gpui::Entity<text_entry::TextEntry>,
    _observe_library_filter: Subscription,
    tools: Option<library_tools::LibraryTools>,
    slide_index: Option<usize>,
    slide_recognition: slide_recognition::SlideRecognition,
    notebook_extras: Option<notebook_extras::NotebookExtras>,
    global_vocabulary_editor: Option<vocabulary_editor::VocabularyEditor>,
    global_vocabulary_message: String,
}

struct SharedLibrary {
    folder: sharing::SharedFolder,
    revisions: Vec<SessionRevision>,
    pending_items: usize,
}

enum OpenedFolder {
    Notebook(PathBuf, Box<Notebook>),
    Shared(SharedLibrary),
    Local(Box<local_library::LocalLibrary>),
}

impl From<local_library::LocalLibrary> for OpenedFolder {
    fn from(library: local_library::LocalLibrary) -> Self {
        Self::Local(Box::new(library))
    }
}

fn open_folder(path: &Path) -> io::Result<OpenedFolder> {
    if path.join("library-id").try_exists()? {
        sharing::SharedFolder::browse_path(path)
    } else if is_local_recording_library(path) {
        local_library::LocalLibrary::open(path.to_owned()).map(OpenedFolder::from)
    } else {
        Notebook::open(path).map(|book| OpenedFolder::Notebook(path.to_owned(), Box::new(book)))
    }
}

fn open_default_library(path: &Path) -> io::Result<OpenedFolder> {
    if path.join("library-id").try_exists()? || path.join("session.json").try_exists()? {
        return open_folder(path);
    }
    std::fs::create_dir_all(path)?;
    let sessions = path.join("sessions");
    if let Err(error) = std::fs::create_dir(&sessions)
        && (error.kind() != io::ErrorKind::AlreadyExists
            || !std::fs::symlink_metadata(&sessions)?.file_type().is_dir())
    {
        return Err(error);
    }
    local_library::LocalLibrary::open(path.to_owned()).map(OpenedFolder::from)
}

fn is_local_recording_library(path: &Path) -> bool {
    !path.join("session.json").exists()
        && (path.join("sessions").is_dir() || path.join("recording-staging").is_dir())
}

impl Reader {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        #[cfg(target_os = "macos")]
        cx.observe_window_activation(window, |_, window, cx| {
            if window.is_window_active() {
                cx.notify();
            }
        })
        .detach();
        let (mut preferences, status) = match preferences::Preferences::load() {
            Ok(preferences) => (preferences, String::new()),
            Err(error) => (
                preferences::Preferences::default(),
                appearance::UiLanguage::System.resolve().message(
                    "could-not-read-the-app-settings",
                    &[("error", (error).to_string())],
                ),
            ),
        };
        if !status.is_empty() {
            preferences.runtime_updates.setup_paused = true;
        }
        let focus = cx.focus_handle();
        let playback_seek = cx.new(|cx| {
            text_entry::TextEntry::localized(cx.focus_handle(), "elapsed-time-for-example-03-25")
        });
        let library_filter_input =
            cx.new(|cx| text_entry::TextEntry::localized(cx.focus_handle(), "filter-recordings"));
        let revision_feedback_input = cx.new(|cx| {
            text_entry::multiline::MultilineTextInput::new(
                cx.focus_handle(),
                preferences
                    .appearance
                    .language
                    .resolve()
                    .text("feedback-for-this-revision"),
            )
            .with_height(px(96.))
        });
        let observe_library_filter = cx.observe(&library_filter_input, |reader, _, cx| {
            reader.search_local_library(cx);
        });
        window.focus(&focus, cx);
        let appearance = preferences.appearance;
        let exclude = preferences.exclude_app_windows_from_capture.unwrap_or(true);
        let capture_privacy_message = if window_privacy::available() {
            window_privacy::apply(window, exclude)
                .err()
                .map(|error| {
                    appearance.language.resolve().message(
                        "could-not-apply-screen-sharing-protection",
                        &[("error", (error).to_string())],
                    )
                })
                .unwrap_or_default()
        } else {
            String::new()
        };
        appearance.apply(window.appearance(), cx);
        cx.defer(move |cx| cx.set_window_appearance(appearance.theme.native_override()));
        let observe_appearance = cx.observe_window_appearance(window, |reader, window, cx| {
            if reader.appearance.theme == appearance::UiTheme::System {
                reader.appearance.apply(window.appearance(), cx);
                cx.notify();
            }
        });
        Self {
            appearance,
            notebook_tab: workspace::NotebookTab::Notes,
            series_templates: preferences.series_templates.clone(),
            recap_selection: None,
            recap_source: None,
            focus_source: None,
            overview_preview: None,
            notebook_tab_focus: std::array::from_fn(|_| cx.focus_handle()),
            transcript_options: false,
            library_options: false,
            today: true,
            overview_scroll: Default::default(),
            original_scroll: Default::default(),
            menu_state: None,
            #[cfg(windows)]
            native_menu: None,
            #[cfg(windows)]
            native_menu_failure: None,
            nav_menu_open: false,
            rail_collapsed: false,
            exports_open: false,
            recap_open: false,
            live_options: false,
            live_text: false,
            live_scroll: Default::default(),
            library_scroll: gpui::ScrollHandle::new(),
            meeting_setting: None,
            setting_focus: cx.focus_handle(),
            last_setting: 0,
            focus_setting: false,
            settings_section: settings::Section::General,
            capture_permissions: false,
            capture_advanced: false,
            connections_advanced: false,
            models_choices_open: false,
            models_tools_open: false,
            settings_tab_focus: std::array::from_fn(|_| cx.focus_handle()),
            settings_scroll: std::array::from_fn(|_| gpui::ScrollHandle::new()),
            chrome_setup: Default::default(),
            onboarding: preferences
                .onboarding_progress
                .as_ref()
                .map(|progress| {
                    onboarding::Onboarding::resume(
                        progress,
                        preferences.refine_after_recording.unwrap_or(true),
                    )
                })
                .or_else(|| onboarding::first_run().then(onboarding::Onboarding::fresh)),
            consent_notice: preferences
                .consent_notice
                .clone()
                .filter(|notice| notice.explicit),
            settings_open: false,
            model_library: Default::default(),
            main_window: window.window_handle(),
            exclude_app_windows_from_capture: exclude,
            capture_privacy_message,
            runtime_updates: runtime_updates::Manager::new(preferences.runtime_updates.clone()),
            notifications: Default::default(),
            app_updates: app_updates::AppUpdates::new(preferences.app_updates.clone()),
            diagnostics: diagnostics::Diagnostics::load(),
            projection_maintenance: Default::default(),
            catalog_monitor: None,
            login_item: Default::default(),
            mcp_settings: Default::default(),
            _observe_appearance: observe_appearance,
            agenda: agenda::Agenda::new(cx),
            reminders: reminders::Reminders::new(preferences.reminders.clone()),
            system_tray: None,
            system_power: power_bridge::PowerBridge::new().ok(),
            quit_after_saving: false,
            notebook: None,
            playback: None,
            playback_outputs: None,
            playback_clock: None,
            playback_settings: playback::PlaybackSettings::default(),
            playback_seek,
            follow_playback: false,
            transcript_tools: Default::default(),
            transcript_import: None,
            selected: 0,
            transcript_timestamps: preferences.transcript_timestamps,
            list: ListState::new(0, ListAlignment::Top, px(240.)),
            focus,
            loading: false,
            status,
            library: None,
            shared_folder: preferences.shared_folder.clone(),
            shared_publish: None,
            snapshot: None,
            shared_revision: None,
            revision_feedback: Vec::new(),
            revision_feedback_input,
            recording: recording::RecordingPanel::from_preferences(&preferences),
            microphone_test: Default::default(),
            companion: companion::Companion::with_trust(preferences.chrome_companion_trust.clone()),
            recording_indicator: preferences.recording_indicator,
            recording_links: recording_links::LinkState::new(preferences.recording_link_auto_start),
            meeting_advisories: meeting_advisories::MeetingAdvisories::new(
                preferences.meeting_detection.clone(),
                window.window_handle(),
                cx,
            ),
            meeting_mute: meeting_mute::MeetingMuteReminder::new(
                preferences.meeting_mute_reminders.unwrap_or(true),
                preferences.mute_with_meeting,
            ),
            speakers: speakers::SpeakerPanel::new(preferences.automatic_speakers.unwrap_or(true)),
            assistant: assistant::AssistantPanel::from_preferences(&preferences),
            assistant_queue: Default::default(),
            drive: drive::Drive::from_links(preferences.drive_links.clone()),
            listing_summaries: Default::default(),
            local_setup: runtime_setup::LocalSetup::from_preferences(&preferences),
            chat: None,
            export_dialog: None,
            collection_export: Default::default(),
            export_options: preferences.export,
            export_filename_template: preferences
                .export_filename_template
                .unwrap_or_else(|| "{title}".into()),
            export_filename_editor: None,
            local_identity: preferences.local_identity,
            local_identity_editor: None,
            local_path: None,
            notes_editor: None,
            correction_editor: None,
            transcript_batch: None,
            meeting_spelling: None,
            spelling_review: None,
            details_editor: None,
            trash_target: None,
            local_library: None,
            library_filter_input,
            _observe_library_filter: observe_library_filter,
            tools: None,
            slide_index: None,
            slide_recognition: slide_recognition::SlideRecognition::new(preferences.slide_ocr),
            notebook_extras: None,
            global_vocabulary_editor: None,
            global_vocabulary_message: String::new(),
        }
    }

    fn open_at_startup(&mut self, requested: Option<PathBuf>, cx: &mut Context<Self>) {
        self.today = requested.is_none();
        if let Some(draft) = &mut self.onboarding {
            draft.requested = requested;
            if draft.device_step() {
                self.start_onboarding_setup(cx);
            }
            self.prepare_onboarding_name(cx);
            return;
        }
        self.start_workspace_services(false, cx);
        self.load_open_folder(requested, cx);
    }

    fn start_workspace_services(&mut self, sample_only: bool, cx: &mut Context<Self>) {
        // Reuse the hardware scan if setup already ran it.
        if !self.recording.model_guide.scan_ready() {
            self.recording.engines.refresh(cx);
            self.scan_models(cx);
            self.refresh_local_setup(cx);
        }
        self.start_diagnostics(cx);
        if !sample_only {
            self.check_for_updates_at_startup(cx);
        }
        self.start_calendar_refreshes(cx);
        self.refresh_drive_backup_jobs(cx);
    }

    fn open_folder_from_launch(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.onboarding {
            draft.requested = Some(path);
            return;
        }
        if self.folder_context_busy() || self.editing_notebook() {
            self.status = language(cx)
                .text("finish-the-current-task-before-opening-another")
                .into();
            cx.notify();
            return;
        }
        self.today = false;
        self.load_open_folder(Some(path), cx);
    }

    fn load_open_folder(&mut self, requested: Option<PathBuf>, cx: &mut Context<Self>) {
        let default = self
            .recording
            .library
            .clone()
            .or_else(|| recording::fallback_library(None));
        if requested.is_none() && default.is_none() {
            return;
        }
        self.loading = true;
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    if let Some(path) = requested {
                        Some(open_folder(&path))
                    } else {
                        default.map(|path| open_default_library(&path))
                    }
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if let Some(result) = result {
                    reader.show(result, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn folder_context_busy(&self) -> bool {
        self.onboarding.is_some()
            || self.trash_target.is_some()
            || self.collection_export_running()
            || self.loading
            || self.settings_open
            || self.editing_collection()
            || self.recording.visible
            || self.assistant.visible()
            || self.notebook_extras.is_some()
            || self.chat_visible()
            || self.export_dialog.is_some()
            || self.shared_publish.is_some()
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        if self.onboarding.is_some()
            || self.trash_target.is_some()
            || self.collection_export_running()
        {
            return;
        }
        if self.editing_notebook() {
            self.status = language(cx)
                .text("save-or-cancel-the-edit-before-opening")
                .into();
            cx.notify();
            return;
        }
        if self.folder_context_busy() {
            return;
        }
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                language(cx)
                    .text("open-a-session-or-sonafolio-library-folder")
                    .into(),
            ),
        });
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let path = match selection.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) => None,
                _ => {
                    _ = reader.update(cx, |reader, cx| {
                        reader.loading = false;
                        reader.status = language(cx)
                            .text("the-system-folder-picker-could-not-be")
                            .into();
                        cx.notify();
                    });
                    return;
                }
            };
            let result = if let Some(path) = path {
                Some(cx.background_spawn(async move { open_folder(&path) }).await)
            } else {
                None
            };
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if let Some(result) = result {
                    reader.show(result, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show(&mut self, result: io::Result<OpenedFolder>, cx: &mut Context<Self>) {
        if result.is_ok() {
            self.tools = None;
            self.chat = None;
            self.assistant.close_view();
            self.notebook_extras = None;
        }
        match result {
            Ok(OpenedFolder::Notebook(path, notebook)) => {
                self.show_notebook(*notebook);
                self.local_path = Some(path);
                self.local_library = None;
                self.library = None;
                self.snapshot = None;
                self.shared_revision = None;
                self.resume_automatic_refinement(cx);
            }
            Ok(OpenedFolder::Shared(library)) => {
                self.notes_editor = None;
                self.playback = None;
                self.snapshot = None;
                self.shared_revision = None;
                self.notebook = None;
                self.local_path = None;
                self.local_library = None;
                self.library = Some(library);
                self.status.clear();
            }
            Ok(OpenedFolder::Local(library)) => {
                if self.local_recordings_path().as_deref() != Some(library.root()) {
                    self.library_filter_input
                        .update(cx, |input, cx| input.clear(cx));
                }
                self.playback = None;
                self.notes_editor = None;
                self.snapshot = None;
                self.shared_revision = None;
                self.notebook = None;
                self.local_path = None;
                self.library = None;
                self.diagnostics.recovery_finished(library.recovery());
                self.status = library.recovery_status(language(cx));
                self.local_library = Some(*library);
                self.refresh_today_commitments(cx);
                self.search_local_library(cx);
                self.refresh_listing_summaries(cx);
            }
            Err(error) => {
                self.note_io_error(diagnostics::Operation::OpenFolder, &error);
                self.status = language(cx).message(
                    "could-not-open-the-folder",
                    &[("error", (error).to_string())],
                )
            }
        }
    }

    fn show_notebook(&mut self, notebook: Notebook) {
        if self
            .notebook
            .as_ref()
            .is_none_or(|old| old.id != notebook.id)
        {
            self.overview_scroll = Default::default();
            self.original_scroll = Default::default();
            self.exports_open = false;
            self.recap_open = false;
            self.notebook_tab = workspace::NotebookTab::Notes;
            self.transcript_options = false;
        }
        if self.notebook.as_ref().is_none_or(|old| {
            old.id != notebook.id || old.active_version != notebook.active_version
        }) {
            self.recap_selection = None;
            self.recap_source = None;
        }
        self.overview_preview = None;
        self.speakers.reset_view();
        self.slide_index = None;
        self.notebook_extras = None;
        self.notes_editor = None;
        self.correction_editor = None;
        self.transcript_batch = None;
        self.meeting_spelling = None;
        self.spelling_review = None;
        self.details_editor = None;
        self.playback = None;
        self.playback_outputs = None;
        self.playback_settings = playback::PlaybackSettings::default();
        self.follow_playback = false;
        self.transcript_tools = Default::default();
        self.selected = 0;
        self.list = ListState::new(notebook.transcript.len(), ListAlignment::Top, px(240.));
        self.notebook = Some(notebook);
        self.status.clear();
    }

    fn editing_notebook(&self) -> bool {
        self.transcript_batch.is_some() || self.editing_notebook_dialog()
    }

    fn editing_notebook_dialog(&self) -> bool {
        self.notes_editor.is_some()
            || self.assistant.reviewing()
            || self.correction_editor.is_some()
            || self.meeting_spelling.is_some()
            || self.spelling_review.is_some()
            || self.details_editor.is_some()
    }

    fn open_revision(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(shared) = &self.library else {
            return;
        };
        let Some(revision) = shared.revisions.get(index).cloned() else {
            return;
        };
        let folder = shared.folder.clone();
        let (item, revision_id) = (revision.item_id, revision.revision_id);
        self.loading = true;
        self.status = language(cx)
            .text("verifying-and-opening-the-shared-notebook")
            .into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let staging = tempfile::tempdir()?;
                    let path = staging.path().join("notebook");
                    let library = folder.open()?;
                    library.materialize(item, revision_id, &path)?;
                    let notebook = Notebook::open(&path)?;
                    let feedback = library.revision_feedback(revision_id);
                    Ok::<_, io::Error>((staging, notebook, feedback))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok((staging, notebook, feedback)) => {
                        reader.show_notebook(notebook);
                        reader.snapshot = Some(staging);
                        reader.shared_revision = Some(revision);
                        reader.revision_feedback.clear();
                        reader.update_revision_feedback(feedback, cx);
                        reader
                            .revision_feedback_input
                            .update(cx, |input, cx| input.clear(cx));
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        reader.status = language(cx)
                            .text("some-shared-files-are-pending-let-google")
                            .into()
                    }
                    Err(error) => {
                        reader.status = language(cx).message(
                            "could-not-verify-the-shared-notebook",
                            &[("error", (error).to_string())],
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_shared_library(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.playback = None;
        self.snapshot = None;
        self.shared_revision = None;
        self.notebook = None;
        self.notes_editor = None;
        self.status.clear();
        cx.notify();
    }

    fn make_revision_current(&mut self, cx: &mut Context<Self>) {
        let (Some(shared), Some(revision)) = (&self.library, &self.shared_revision) else {
            return;
        };
        if self.loading || !revision.has_conflict {
            return;
        }
        let item = revision.item_id;
        let chosen = revision.revision_id;
        let reviewed = shared
            .revisions
            .iter()
            .filter(|rev| rev.item_id == item)
            .map(|rev| rev.revision_id)
            .collect::<Vec<_>>();
        let folder = shared.folder.clone();
        self.loading = true;
        self.status = language(cx).text("publishing-the-chosen-revision").into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let library = folder.open()?;
                    library
                        .resolve(item, chosen, &reviewed)
                        .map(|revision| (revision.revision_id, library.session_catalog().ok()))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok((revision_id, catalog)) => {
                        if let Some((library, catalog)) = reader.library.as_mut().zip(catalog) {
                            library.revisions = catalog.revisions;
                            library.pending_items = catalog.pending_items;
                        }
                        if let Some(opened) = &mut reader.shared_revision {
                            opened.revision_id = revision_id;
                            opened.has_conflict = false;
                        }
                        reader.status = language(cx)
                            .text("choice-saved-in-the-shared-folder-earlier")
                            .into();
                    }
                    Err(error) => {
                        reader.status = language(cx).message(
                            "could-not-choose-this-revision",
                            &[("error", (error).to_string())],
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.correction_editor.is_none()
            && self
                .notebook
                .as_ref()
                .is_some_and(|book| index < book.transcript.len())
        {
            if self.selected != index
                && let Some(position) = self
                    .notebook
                    .as_ref()
                    .and_then(|book| book.transcript.get(index))
                    .map(|row| Duration::from_millis(row.start_ms))
                && let Some(playback) = &mut self.playback
                && let Err(error) = playback.seek(position, self.playback_settings)
            {
                self.status = language(cx).message(
                    "could-not-seek-retained-audio",
                    &[("error", (error).to_string())],
                );
            }
            self.selected = index;
            self.list.scroll_to_reveal_item(index);
            cx.notify();
        }
    }

    fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        if self.recording.visible
            || self.assistant.visible()
            || self.tools.is_some()
            || self.shared_publish.is_some()
            || (self.transcript_batch.is_none() && self.editing_notebook_dialog())
        {
            return;
        }
        let Some(book) = &self.notebook else {
            return;
        };
        if book.audio.is_empty() {
            return;
        }
        let files = book.audio.clone();
        let fallback_duration = Duration::from_millis(book.duration_ms);
        let start_ms = book
            .transcript
            .get(self.selected)
            .map_or(0, |row| row.start_ms);
        let result = if let Some(playback) = &mut self.playback {
            playback.toggle(self.playback_settings)
        } else {
            playback::Playback::open(
                &files,
                fallback_duration,
                Duration::from_millis(start_ms),
                true,
                self.playback_settings,
            )
            .map(|playback| self.playback = Some(playback))
        };
        match result {
            Ok(()) => {
                self.status.clear();
                if self
                    .playback
                    .as_ref()
                    .is_some_and(playback::Playback::is_playing)
                {
                    self.start_playback_clock(cx);
                }
            }
            Err(error) => {
                self.status = language(cx).message(
                    "could-not-play-the-retained-audio",
                    &[("error", (error).to_string())],
                );
            }
        }
        cx.notify();
    }

    fn start_playback_clock(&mut self, cx: &mut Context<Self>) {
        self.playback_clock = Some(cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let running = reader
                    .update(cx, |reader, cx| {
                        let Some(playback) = &mut reader.playback else {
                            return false;
                        };
                        if playback.output_lost() {
                            playback.pause();
                            playback.stop_speaker_sample();
                            reader.status = language(cx).text("playback-device-lost").into();
                            cx.notify();
                            return false;
                        }
                        let follow = playback.is_playing();
                        if playback.finished() {
                            playback.pause();
                        }
                        playback.finish_speaker_sample();
                        let active = playback.is_playing() || playback.speaker_sample().is_some();
                        if follow {
                            reader.update_followed_row(cx);
                        }
                        cx.notify();
                        active
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        }));
    }
}

impl Render for Reader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_menus(cx);
        #[cfg(windows)]
        if let Some(menu) = &mut self.native_menu {
            menu.remember_focus(window, cx);
        }
        self.sync_library_catalog(cx);
        self.prepare_onboarding_name(cx);
        self.sync_overview(cx);
        if let Some(focus) = self.focus_source.take() {
            window.focus(&focus, cx);
        }
        if self.settings_open && std::mem::take(&mut self.focus_setting) {
            window.focus(&self.setting_focus, cx);
        }
        self.focus_correction(window, cx);
        self.focus_meeting_spelling(window, cx);
        self.focus_voice_editor(window, cx);
        self.focus_search(window, cx);
        self.focus_details(window, cx);
        self.focus_collection_details(window, cx);
        self.focus_chat(window, cx);
        self.focus_transcript_find(window, cx);
        let palette = colors(cx);
        let navigating = self.onboarding.is_none()
            && !self.settings_open
            && !self.recording.visible
            && !self.assistant.visible()
            && self.notebook_extras.is_none()
            && !self.chat_visible()
            && self.export_dialog.is_none()
            && !self.collection_export_running()
            && self.shared_publish.is_none()
            && self.trash_target.is_none()
            && !self.editing_notebook()
            && !self.editing_collection();
        self.sync_today_source(
            navigating
                && self.today
                && self.notebook.is_none()
                && self.library.is_none()
                && self.tools.is_none(),
            cx,
        );
        let width = window.viewport_size().width;
        let narrow = width < px(660.);
        let compact = width < px(1010.) || self.rail_collapsed;
        let mut heading = div().flex().flex_wrap().gap_2().items_center();
        if !self.recording.visible && self.onboarding.is_none() && self.trash_target.is_none() {
            if self.recording.live_recording() {
                heading = heading.children(self.render_live_bar(cx));
            } else if !self.settings_open
                && !navigating
                && !self.recording.busy_with_audio()
                && !self.editing_notebook()
                && (self.assistant.visible()
                    || self.chat_visible()
                    || self.notebook_extras.is_some())
            {
                heading = heading.child(button(
                    "recording-setup",
                    language(cx).text("main-new-recording").into(),
                    Reader::show_recording_setup,
                    cx,
                ));
            }
        }
        if navigating && self.shared_revision.is_some() {
            heading = heading.child(crate::back_button(
                "shared-back",
                language(cx).text("back-to-shared-notebooks").into(),
                Self::show_shared_library,
                cx,
            ));
        }
        if self.can_open_saved_recording() {
            heading = heading.child(button(
                "open-saved-recording",
                language(cx).text("open-saved-recording").into(),
                Reader::open_saved_recording,
                cx,
            ));
        }
        let mut body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .children(self.pending_recordings(cx))
            .children(self.render_chrome_pairing(cx))
            .children(self.render_companion_approval(cx));
        if let Some(draft) = &self.onboarding {
            body = body.child(self.render_onboarding(draft, cx));
        } else if let Some(target) = &self.trash_target {
            body = body.child(self.render_trash_confirmation(target, cx));
        } else if self.settings_open {
            body = if self.model_library.open {
                body.child(self.render_model_library(width < px(860.), cx))
            } else {
                body.child(self.render_settings(width >= px(1100.), cx))
            };
        } else if self.recording.visible {
            body = body.child(self.recording.render(self, width >= px(1010.), cx));
        } else if self.assistant.visible() {
            body = body.child(self.assistant.render(&self.local_setup, &self.drive, cx));
        } else if let Some(extras) = &self.notebook_extras {
            body = body.child(extras.render(
                self.notebook.as_ref(),
                &self.local_setup,
                &self.assistant,
                cx,
            ));
        } else if let Some(chat) = self.chat.as_ref().filter(|chat| chat.visible()) {
            body = body.child(chat.render(self.assistant.enabled, &self.local_setup, cx));
        } else if let Some(dialog) = &self.export_dialog {
            body = body.child(dialog.render(self.shared_folder.as_ref(), cx));
        } else if let Some(dialog) = &self.shared_publish {
            body = body.child(dialog.render(self.loading, cx));
        } else if let Some(editor) = &self.details_editor {
            body = body.child(editor.render(self.notebook.as_ref(), cx));
        } else if self.tools.is_some() {
            body = body.child(self.render_library_tools(cx));
        } else if let Some(book) = &self.notebook {
            let entity = cx.entity();
            body = body.child(self.notebook_header(book, narrow, cx));
            body = body.children(self.render_automatic_refinement(cx));
            let alongside = width >= px(1190.) && !self.editing_notebook();
            let editing = self.editing_notebook();
            let tab = self.notebook_tab;
            let mut controls = div()
                .id("notebook-controls")
                .flex()
                .flex_col()
                .gap_3()
                .min_h_0();
            if editing {
                controls = controls
                    .flex_1()
                    .overflow_y_scroll()
                    .child(self.notebook_actions(book, cx));
            } else {
                match tab {
                    workspace::NotebookTab::Notes => {
                        body = body.child(self.notebook_overview(book, width >= px(1010.), cx));
                    }
                    workspace::NotebookTab::Presentations => {
                        let gallery = self.presentation_gallery(book, width >= px(980.), cx);
                        body = body.child(
                            div()
                                .flex()
                                .flex_1()
                                .min_h_0()
                                .gap_4()
                                .child(div().flex().flex_col().flex_1().min_w_0().child(gallery))
                                .when(alongside, |s| s.child(self.notes_sidebar(book, cx))),
                        );
                    }
                    workspace::NotebookTab::People => {
                        controls = controls
                            .flex_1()
                            .overflow_y_scroll()
                            .child(self.render_speakers(book, cx));
                    }
                    workspace::NotebookTab::Details => {
                        controls = controls
                            .flex_1()
                            .overflow_y_scroll()
                            .child(self.notebook_actions(book, cx))
                            .child(div().text_sm().text_color(palette.muted).child(
                                notebook_actions::version_label(&book.active_version, language(cx)),
                            ));
                        if self.local_path.is_some() {
                            controls = controls.child(button(
                                "share-publish",
                                language(cx).text("publish-to-shared-folder").into(),
                                Reader::publish_shared_copy,
                                cx,
                            ));
                        } else if self.shared_revision.is_some() {
                            controls = controls.child(button(
                                "share-copy",
                                language(cx).text("get-a-local-working-copy").into(),
                                Reader::download_shared_copy,
                                cx,
                            ));
                        }
                        controls = controls.child(button(
                            "share-notebook-zip",
                            language(cx).text("main-share-notebook").into(),
                            Reader::show_notebook_share,
                            cx,
                        ));
                    }
                    workspace::NotebookTab::Transcript => {
                        controls = controls
                            .flex_shrink_0()
                            .max_h(window.viewport_size().height * 0.38)
                            .overflow_y_scroll()
                            .child(self.render_transcript_tools(cx));
                        if self.transcript_options && !book.audio.is_empty() {
                            controls = controls.child(playback::render_controls(
                                playback::PlaybackView {
                                    playback: self.playback.as_ref(),
                                    files: &book.audio,
                                    settings: self.playback_settings,
                                    follow: self.follow_playback,
                                    selected_ms: book
                                        .transcript
                                        .get(self.selected)
                                        .map_or(0, |r| r.start_ms),
                                    fallback_duration_ms: book.duration_ms,
                                    seek_input: &self.playback_seek,
                                },
                                cx,
                            ));
                        }
                        if self.transcript_options {
                            controls = controls.child(self.notebook_actions(book, cx));
                        }
                    }
                }
            }
            if self
                .shared_revision
                .as_ref()
                .is_some_and(|revision| revision.has_conflict)
            {
                controls = controls.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .py_2()
                        .child(language(cx).text("this-notebook-has-conflicting-revisions"))
                        .child(button(
                            "choose-revision",
                            language(cx).text("make-this-version-current").into(),
                            Reader::make_revision_current,
                            cx,
                        )),
                );
            }
            body = body.child(controls);
            if !editing && tab == workspace::NotebookTab::Transcript {
                if book.transcript.is_empty() {
                    body = body.child(
                        div()
                            .pt_4()
                            .child(language(cx).text("this-notebook-has-no-transcript-rows")),
                    );
                } else {
                    let rows = list(self.list.clone(), move |index, _, cx| {
                        let reader = entity.read(cx);
                        let book = reader.notebook.as_ref().unwrap();
                        let row = &book.transcript[index];
                        let locale = language(cx);
                        let label = speakers::speaker_label(row, locale);
                        let title = if row.timing_unavailable {
                            format!("{}, {label}", locale.text("time-unavailable"))
                        } else {
                            match transcript_timestamp(
                                book,
                                row.start_ms,
                                reader.transcript_timestamps,
                            ) {
                                Some(stamp) => format!("{stamp}  {label}"),
                                None => label,
                            }
                        };
                        let cue = (row.source == "Remote"
                            && !row.marker
                            && row.speaker_participant_id.is_none()
                            && (row.cluster_key.is_none()
                                || speakers::anonymous_speaker(row).is_some()))
                        .then(|| {
                            book.meeting_cues
                                .line(row.start_ms, row.end_ms)
                                .or_else(|| {
                                    reader
                                        .saved_voice_cue(row)
                                        .map(sonafolio_notebook::speaker_hints::LineCue::SavedVoice)
                                })
                        })
                        .flatten()
                        .map(|cue| speakers::transcript_cue(cue, locale));
                        let description = match &cue {
                            Some(cue) => format!("{title}. {}. {cue}", row.text),
                            None => format!("{title}. {}", row.text),
                        };
                        let weak = entity.downgrade();
                        let click = weak.clone();
                        let review = weak.clone();
                        let suggestion = reader
                            .local_path
                            .as_ref()
                            .and_then(|_| reader.transcript_tools.spelling_suggestion(row, locale));
                        div()
                            .id(("transcript", index))
                            .role(Role::Button)
                            .aria_label(description)
                            .bg(
                                if reader.selected == index
                                    || reader.transcript_tools.selected(index)
                                {
                                    palette.selected
                                } else if reader.transcript_tools.find_match(index) {
                                    palette.surface
                                } else {
                                    palette.background
                                },
                            )
                            .hover(|style| style.bg(palette.surface))
                            .cursor_pointer()
                            .px_3()
                            .py_2()
                            .border_b_1()
                            .border_color(palette.border)
                            .child(div().text_sm().text_color(palette.muted).child(title))
                            .child(div().child(row.text.clone()))
                            .when_some(suggestion, |line, (label, _)| {
                                line.child(
                                    div()
                                        .id(("review-word", index))
                                        .role(Role::Button)
                                        .aria_label(label.clone())
                                        .text_sm()
                                        .text_color(palette.accent)
                                        .hover(|s| s.underline())
                                        .child(label)
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            _ = review.update(cx, |r, c| {
                                                r.review_spelling_suggestion(index, c)
                                            });
                                        }),
                                )
                            })
                            .when_some(cue, |line, cue| {
                                line.child(div().text_sm().text_color(palette.muted).child(cue))
                            })
                            .on_click(move |event, _, cx| {
                                let modifiers = event.modifiers();
                                _ = click.update(cx, |reader, cx| {
                                    reader.click_transcript(
                                        index,
                                        modifiers.shift,
                                        modifiers.control || modifiers.platform,
                                        cx,
                                    )
                                });
                            })
                            .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                                _ = weak.update(cx, |reader, cx| {
                                    reader.click_transcript(index, false, false, cx)
                                });
                            })
                            .into_any_element()
                    })
                    .mt_3()
                    .flex_1()
                    .min_h_0()
                    .min_w_0();
                    body = body.child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .gap_4()
                            .child(rows)
                            .when(alongside, |s| s.child(self.notes_sidebar(book, cx))),
                    );
                }
            }
        } else if self.today && self.library.is_none() {
            body = body.child(self.render_today(narrow, cx));
        } else if self.local_library.is_some() {
            body = body.child(self.render_local_library(narrow, cx));
        } else if let Some(shared) = &self.library {
            let heading = language(cx).text("shared-notebooks");
            body = body.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .id("shared-title")
                            .role(Role::Heading)
                            .aria_level(2)
                            .aria_label(heading)
                            .map(crate::typography::page)
                            .child(heading),
                    )
                    .child(button(
                        "refresh-shared-notebooks",
                        language(cx).text("refresh").into(),
                        Reader::refresh_shared_library,
                        cx,
                    )),
            );
            if shared.pending_items > 0 {
                let count = shared.pending_items;
                let notice = language(cx).message(
                    "shared-notebooks-could-not-be-read-refresh",
                    &[("count", (count).to_string())],
                );
                body = body.child(
                    div()
                        .id("shared-notebooks-pending")
                        .role(Role::Status)
                        .aria_label(notice.clone())
                        .child(notice),
                );
            }
            if !self.loading && shared.revisions.is_empty() && shared.pending_items == 0 {
                body = body.child(div().pt_4().child(
                    language(cx).text("finished-notebooks-will-appear-here-after-publication"),
                ));
            } else if !self.loading && !shared.revisions.is_empty() {
                let mut revisions = div()
                    .id("shared-revisions")
                    .flex()
                    .flex_col()
                    .gap_2()
                    .mt_3()
                    .overflow_y_scroll();
                for (index, revision) in shared.revisions.iter().enumerate() {
                    let label = if revision.has_conflict {
                        {
                            let id = revision.revision_id.to_string();
                            let id = &id[..8];
                            let title = &revision.title;
                            language(cx).message(
                                "conflicting-revision",
                                &[("title", (title).to_string()), ("id", (id).to_string())],
                            )
                        }
                    } else {
                        revision.title.clone()
                    };
                    revisions = revisions.child(button(
                        ("revision", index),
                        label,
                        move |reader, cx| reader.open_revision(index, cx),
                        cx,
                    ));
                }
                body = body.child(revisions);
            }
        } else {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_3()
                    .text_color(palette.muted)
                    .pt_6()
                    .child(language(cx).text("open-a-session-local-recordings-folder-or")),
            );
        }
        let context = if self.recording.has_recording_controls() {
            "Notebook RecordingControls"
        } else if self.correction_editor.is_some() {
            "Notebook NotebookCorrection"
        } else if self.details_editor.is_some() {
            "Notebook NotebookDetails"
        } else if self.chat_visible() {
            "Notebook NotebookQuestions"
        } else if self.editing_collection_details() {
            "Notebook NotebookCollection"
        } else if matches!(&self.tools, Some(library_tools::LibraryTools::Search(_))) {
            "Notebook NotebookSearch"
        } else if navigating
            && self.notebook.is_some()
            && self.tools.is_none()
            && self.notebook_tab == workspace::NotebookTab::Transcript
        {
            "Notebook TranscriptReview"
        } else {
            "Notebook"
        };
        let route = if self.onboarding.is_some() {
            "welcome"
        } else if self.recording.visible {
            "recorder"
        } else if self.settings_open {
            "settings"
        } else if self.export_dialog.is_some() {
            "share"
        } else if self.tools.is_some() {
            "library-tools"
        } else if self.notebook.is_some() {
            match self.notebook_tab {
                workspace::NotebookTab::Notes => "notes",
                workspace::NotebookTab::Transcript => "transcript",
                workspace::NotebookTab::Presentations => "slides",
                workspace::NotebookTab::People => "people",
                workspace::NotebookTab::Details => "details",
            }
        } else if self.today {
            "today"
        } else {
            "meetings"
        };
        let saved = self.status == language(cx).text("recording-saved");
        let content = div()
            .min_h_0()
            .flex_1()
            .min_w_0()
            .when(!narrow, |s| s.h_full())
            .flex()
            .flex_col()
            .gap_2()
            .px(px(if compact { 16. } else { 30. }))
            .py(px(if compact { 14. } else { 22. }))
            .child(heading)
            .when_some(self.render_recording_link_stop(cx), |root, prompt| {
                root.child(prompt)
            })
            .when_some(
                self.onboarding
                    .is_none()
                    .then(|| self.render_meeting_notice(cx))
                    .flatten(),
                |root, notice| root.child(notice),
            )
            .children(self.render_reminder(cx))
            .child(gpui::AnimationExt::with_animation(
                body.gap_3(),
                route,
                gpui::Animation::new(Duration::from_millis(160)),
                |s, t| s.opacity(0.82 + 0.18 * t),
            ))
            .when_some(self.runtime_update_notice(cx), |root, notice| {
                root.child(notice)
            })
            .when(!self.status.is_empty(), |root| {
                root.child(
                    div()
                        .id("status")
                        .role(Role::Status)
                        .aria_label(self.status.clone())
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(saved, |s| {
                            s.child(gpui::AnimationExt::with_animation(
                                div().child(workspace::glyph(
                                    workspace::icon!("check"),
                                    18.,
                                    palette.accent,
                                )),
                                "saved-check",
                                gpui::Animation::new(Duration::from_millis(210)),
                                |s, t| s.opacity(t),
                            ))
                        })
                        .text_sm()
                        .child(self.status.clone()),
                )
            });
        div()
            .id("reader")
            .track_focus(&self.focus)
            .key_context(context)
            .on_action(cx.listener(Reader::menu_command))
            .on_action(cx.listener(|r, _: &ToggleRail, _, c| {
                r.rail_collapsed = !r.rail_collapsed;
                c.notify()
            }))
            .on_action(cx.listener(|r, _: &PauseCapture, _, c| {
                if r.recording.has_recording_controls() {
                    r.pause_or_resume(c)
                }
            }))
            .on_action(cx.listener(move |r, _: &ToggleTranscript, _, c| {
                if r.recording.visible && r.recording.live_recording() {
                    r.live_text = !r.live_text;
                    c.notify();
                } else if navigating
                    && r.notebook.is_some()
                    && r.tools.is_none()
                    && !r.editing_notebook()
                {
                    let tab = if r.notebook_tab == workspace::NotebookTab::Transcript {
                        workspace::NotebookTab::Notes
                    } else {
                        workspace::NotebookTab::Transcript
                    };
                    r.select_notebook_tab(tab, c);
                }
            }))
            .on_action(cx.listener(|reader, _: &Open, _, cx| reader.open(cx)))
            .on_action(
                cx.listener(|reader, _: &OpenTranscriptFind, _, cx| {
                    reader.open_transcript_find(cx)
                }),
            )
            .on_action(cx.listener(|reader, _: &NextTranscriptMatch, _, cx| {
                reader.find_transcript(false, cx)
            }))
            .on_action(cx.listener(|reader, _: &CloseTranscriptFind, _, cx| {
                reader.close_transcript_find(cx)
            }))
            .on_action(cx.listener(|reader, _: &CopyTranscriptText, _, cx| {
                reader.copy_transcript(false, cx)
            }))
            .on_action(cx.listener(|reader, _: &CopyTranscriptCitation, _, cx| {
                reader.copy_transcript(true, cx)
            }))
            .on_action(cx.listener(|reader, _: &SaveCorrection, _, cx| reader.save_correction(cx)))
            .on_action(cx.listener(|reader, _: &SaveDetails, _, cx| reader.save_details_edit(cx)))
            .on_action(cx.listener(|reader, _: &SubmitQuestion, _, cx| reader.submit_chat(cx)))
            .on_action(
                cx.listener(|reader, _: &SaveCollection, _, cx| reader.save_collection_details(cx)),
            )
            .on_action(
                cx.listener(|reader, _: &RunLibrarySearch, _, cx| reader.run_local_search(cx)),
            )
            .on_action(cx.listener(|reader, _: &AskSelectedDocumentPages, _, cx| {
                reader.ask_selected_document_pages(cx);
            }))
            .on_action(cx.listener(|reader, _: &PlayPause, _, cx| reader.toggle_playback(cx)))
            .on_action(cx.listener(|reader, _: &ToggleRecordingMicrophone, _, cx| {
                reader.toggle_recording_microphone(cx);
            }))
            .on_action(cx.listener(|reader, _: &Previous, _, cx| {
                reader.select(reader.selected.saturating_sub(1), cx)
            }))
            .on_action(cx.listener(|reader, _: &Next, _, cx| {
                reader.select(reader.selected.saturating_add(1), cx)
            }))
            .on_action(cx.listener(|_, _: &Tab, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &BackTab, window, cx| window.focus_prev(cx)))
            .flex()
            .flex_col()
            .size_full()
            .relative()
            .map(typography::body)
            .bg(palette.background)
            .text_color(palette.text)
            .children(self.menu_bar(window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .when(narrow, |s| s.flex_col())
                    .when(!narrow, |s| s.flex_row())
                    .when(self.onboarding.is_none() && !narrow, |root| {
                        root.child(self.workspace_rail(navigating, compact, cx))
                    })
                    .when(self.onboarding.is_none() && narrow, |root| {
                        root.child(self.mobile_navigation(navigating, cx))
                    })
                    .child(content),
            )
            .children(self.render_download_toast((width - px(36.)).max(px(0.)), cx))
    }
}

fn button<F>(
    id: impl Into<gpui::ElementId>,
    label: String,
    activate: F,
    cx: &mut Context<Reader>,
) -> gpui_base::Button
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    styled_button(id, label, ButtonKind::Standard, activate, cx)
}

fn secondary_button<F>(
    id: impl Into<gpui::ElementId>,
    label: String,
    activate: F,
    cx: &mut Context<Reader>,
) -> gpui_base::Button
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    styled_button(id, label, ButtonKind::Secondary, activate, cx)
}

enum ButtonKind {
    Standard,
    Secondary,
    Back,
}

fn back_button<F>(
    id: impl Into<gpui::ElementId>,
    label: String,
    activate: F,
    cx: &mut Context<Reader>,
) -> gpui_base::Button
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    styled_button(id, label, ButtonKind::Back, activate, cx)
}

fn styled_button<F>(
    id: impl Into<gpui::ElementId>,
    label: String,
    kind: ButtonKind,
    activate: F,
    cx: &mut Context<Reader>,
) -> gpui_base::Button
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    let palette = colors(cx);
    let back = matches!(kind, ButtonKind::Back);
    let secondary = matches!(kind, ButtonKind::Secondary);
    let width = workspace::action_width(&label, secondary);
    workspace::action(id, label.clone(), activate, cx)
        .flex()
        .w(width)
        .flex_shrink_0()
        .min_w_0()
        .min_h(px(if secondary { 30. } else { 36. }))
        .max_w_full()
        .items_center()
        .justify_center()
        .text_sm()
        .font_weight(gpui::FontWeight::MEDIUM)
        .rounded_md()
        .px_3()
        .py(px(if secondary { 4. } else { 6. }))
        .border_1()
        .border_color(if secondary {
            palette.background
        } else {
            palette.border
        })
        .bg(if secondary {
            palette.background
        } else {
            palette.surface
        })
        .text_color(palette.text)
        .hover(|style| style.bg(palette.selected))
        .focus_visible(|style| style.border_color(palette.accent))
        .when(back, |b| b.text_color(palette.accent))
        .child(controls::action_label(label))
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

fn transcript_timestamp(book: &Notebook, elapsed: u64, style: TimestampStyle) -> Option<String> {
    match style {
        TimestampStyle::Hidden => None,
        TimestampStyle::Elapsed => Some(timestamp(elapsed)),
        TimestampStyle::Clock => {
            let clock = || {
                let start =
                    chrono::DateTime::parse_from_rfc3339(book.started_at_utc.as_deref()?).ok()?;
                let offset =
                    chrono::FixedOffset::east_opt(book.utc_offset_minutes.checked_mul(60)?)?;
                let elapsed = chrono::TimeDelta::try_milliseconds(elapsed.try_into().ok()?)?;
                let at = start.with_timezone(&offset).checked_add_signed(elapsed)?;
                Some(at.format("%H:%M:%S").to_string())
            };
            clock().or_else(|| Some(timestamp(elapsed)))
        }
    }
}

fn main() {
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(sonafolio_speech::cohere::HELPER))
    {
        std::process::exit(i32::from(sonafolio_speech::cohere::worker().is_err()));
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--mcp")) {
        if let Err(error) = sonafolio_mcp::cli::serve(std::env::args_os().skip(2)) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if sonafolio_browser_bridge::host::dispatch() {
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--verify-google-oauth"))
    {
        use sonafolio_google::GoogleClient;

        let configured = match std::env::var("SONAFOLIO_GOOGLE_EXPECTED_CLIENT_ID") {
            Ok(id) => GoogleClient::has_packaged_client(&id),
            Err(std::env::VarError::NotPresent)
                if std::env::var("SONAFOLIO_VERIFY_GOOGLE_OAUTH").as_deref() != Ok("true") =>
            {
                GoogleClient::has_packaged_credentials()
            }
            Err(_) => false,
        };
        if !configured {
            eprintln!("The packaged Google Desktop OAuth credentials failed verification.");
        }
        std::process::exit(i32::from(!configured));
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--probe-cuda-driver")) {
        if let Some(version) = cuda_driver::version() {
            println!("{version}");
            return;
        }
        std::process::exit(1);
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--probe-amd-gpus")) {
        let names = amd_driver::architectures().unwrap_or_default();
        println!(
            "{}",
            serde_json::to_string(&names).expect("GPU identifiers are strings")
        );
        std::process::exit(i32::from(names.is_empty()));
    }

    sonafolio_speakers::set_runtime_locator(runtime_updates::speaker_root);
    sonafolio_app_updates::bootstrap();
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    if first.as_deref() == Some(std::ffi::OsStr::new("--verify-update-key")) {
        let matches = args.next().is_some_and(|arg| {
            arg.to_str()
                .is_some_and(sonafolio_app_updates::expects_release_key)
        });
        std::process::exit(if matches && args.next().is_none() {
            0
        } else {
            1
        });
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("--evaluate-voices")) {
        let code = match (args.next(), args.next(), args.next()) {
            (Some(dataset), Some(report), None) => {
                speakers::evaluate_voices(Path::new(&dataset), Path::new(&report))
            }
            _ => {
                eprintln!("sonafolio-desktop --evaluate-voices <dataset.json> <report.json>");
                1
            }
        };
        std::process::exit(code);
    }
    let companion_launch = first.as_deref() == Some(std::ffi::OsStr::new("--chrome-companion"));
    let first = first.filter(|_| !companion_launch);
    let recording_url = first
        .as_deref()
        .and_then(std::ffi::OsStr::to_str)
        .filter(|input| recording_links::is_recording_url(input));
    let invocation = recording_url.and_then(recording_links::parse);
    if recording_url.is_some() && invocation.is_none() {
        return;
    }
    let path = recording_url
        .is_none()
        .then_some(first)
        .flatten()
        .map(PathBuf::from);
    let (link_sender, link_receiver) = recording_links::channel();
    #[cfg(any(windows, unix))]
    let _local_links = recording_links::profile_name().and_then(|profile| {
        match recording_links::listen(&profile, link_sender.clone()) {
            Ok(service) => {
                #[cfg(windows)]
                recording_links::refresh_registration(&profile);
                Some(service)
            }
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                if companion_launch {
                    std::process::exit(0);
                }
                let intent = invocation
                    .clone()
                    .or_else(|| {
                        path.as_ref()
                            .and_then(|path| std::path::absolute(path).ok())
                            .map(recording_links::Invocation::OpenPath)
                    })
                    .unwrap_or(recording_links::Invocation::Activate);
                let delivered = recording_links::forward(&profile, &intent).is_ok();
                if !delivered && !matches!(intent, recording_links::Invocation::Activate) {
                    let _ =
                        recording_links::forward(&profile, &recording_links::Invocation::Activate);
                }
                std::process::exit(i32::from(!delivered));
            }
            Err(_) => None,
        }
    });
    if let Some(invocation) = invocation {
        recording_links::enqueue(&link_sender, invocation);
    }
    let (_companion_listener, companion_receiver) = companion::listen();
    let application = gpui_platform::application();
    #[cfg(target_os = "macos")]
    {
        let reopen = link_sender.clone();
        application.on_reopen(move |_| {
            recording_links::enqueue(&reopen, recording_links::Invocation::Activate);
        });
        application.on_open_urls(move |urls| {
            for request in urls.iter().take(8).filter_map(|url| {
                recording_links::parse(url).or_else(|| recording_links::file_url(url))
            }) {
                recording_links::enqueue(&link_sender, request);
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    drop(link_sender);
    application.run(move |cx: &mut App| {
        gpui_base::init(cx);
        workspace::register_fonts(cx);
        let preferred = size(px(1060.), px(740.));
        let initial = cx
            .primary_display()
            .map(|display| {
                let available = display.visible_bounds().size;
                size(
                    preferred.width.min(available.width),
                    preferred.height.min(available.height),
                )
            })
            .unwrap_or(preferred);
        let bounds = Bounds::centered(None, initial, cx);
        menus::bind(cx);
        text_entry::bind_keys(cx);
        text_entry::multiline::bind_keys(cx);
        #[cfg(target_os = "macos")]
        {
            cx.bind_keys([KeyBinding::new("cmd-h", HideSonafolio, None)]);
            cx.on_action(|_: &HideSonafolio, cx| cx.defer(|cx| cx.hide()));
        }
        cx.bind_keys([
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-shift-t"
                } else {
                    "ctrl-shift-t"
                },
                ToggleTranscript,
                Some("Notebook"),
            ),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-shift-l"
                } else {
                    "ctrl-shift-l"
                },
                ToggleRail,
                Some("Notebook"),
            ),
            KeyBinding::new("tab", Tab, Some("Notebook")),
            KeyBinding::new("shift-tab", BackTab, Some("Notebook")),
            KeyBinding::new("space", PlayPause, Some("TranscriptReview")),
            KeyBinding::new("up", Previous, Some("TranscriptReview")),
            KeyBinding::new("down", Next, Some("TranscriptReview")),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-f"
                } else {
                    "ctrl-f"
                },
                OpenTranscriptFind,
                Some("TranscriptReview"),
            ),
            KeyBinding::new(
                "enter",
                NextTranscriptMatch,
                Some("TranscriptFind > TextInput"),
            ),
            KeyBinding::new("escape", CloseTranscriptFind, Some("TranscriptFind")),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-c"
                } else {
                    "ctrl-c"
                },
                CopyTranscriptText,
                Some("TranscriptReview && !TextInput"),
            ),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-shift-c"
                } else {
                    "ctrl-shift-c"
                },
                CopyTranscriptCitation,
                Some("TranscriptReview && !TextInput"),
            ),
            KeyBinding::new(
                "enter",
                SaveCorrection,
                Some("NotebookCorrection > TextInput"),
            ),
            KeyBinding::new(
                "enter",
                RunLibrarySearch,
                Some("NotebookSearch > TextInput"),
            ),
            KeyBinding::new(
                "enter",
                AskSelectedDocumentPages,
                Some("SelectedDocumentQuestion > TextInput"),
            ),
            KeyBinding::new("enter", SaveDetails, Some("NotebookDetails > TextInput")),
            KeyBinding::new(
                "enter",
                SaveCollection,
                Some("NotebookCollection > TextInput"),
            ),
            KeyBinding::new(
                "enter",
                SubmitQuestion,
                Some("NotebookQuestions > TextInput"),
            ),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-o"
                } else {
                    "ctrl-o"
                },
                Open,
                Some("Notebook"),
            ),
        ]);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // Install the close handler and tray before a Windows window can receive input.
                // A failed tray leaves the window visible with its normal close behavior.
                show: !cfg!(windows) && !companion_launch,
                focus: !companion_launch,
                #[cfg(windows)]
                window_background: gpui::WindowBackgroundAppearance::MicaBackdrop,
                #[cfg(target_os = "linux")]
                icon: image::load_from_memory(include_bytes!("../../../assets/brand/mark-128.png"))
                    .ok()
                    .map(|mark| std::sync::Arc::new(mark.into_rgba8())),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Sonafolio".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx| {
                    let mut reader = Reader::new(window, cx);
                    reader.install_system_tray(window, cx);
                    let weak = cx.weak_entity();
                    App::on_action(cx, move |_: &menus::QuitApp, app| {
                        let _ = weak.update(app, |r, c| {
                            if r.request_application_quit(c) {
                                c.quit()
                            }
                        });
                    });
                    reader.open_at_startup(path, cx);
                    reader.monitor_recording_links(link_receiver, cx);
                    reader.repair_chrome_registration(cx);
                    reader.monitor_companion(companion_receiver, cx);
                    reader.monitor_meeting_apps(cx);
                    reader.monitor_meeting_mute(cx);
                    reader.monitor_reminders(cx);
                    reader
                })
            },
        );
        cx.spawn(async move |cx| {
            let opened = opened.await;
            cx.update(|cx| match opened {
                Err(error) => {
                    eprintln!("Could not open Sonafolio: {error:#}");
                    cx.quit();
                }
                Ok(handle) if !companion_launch => {
                    #[cfg(windows)]
                    tray_integration::activate_main_window(handle.into(), cx);
                    #[cfg(not(windows))]
                    {
                        let _ = handle;
                        cx.activate(true);
                    }
                }
                Ok(_) => {}
            });
        })
        .detach();
    });
}
