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
mod controls;
mod credential_store;
#[cfg(all(windows, target_arch = "x86_64"))]
mod cuda_driver;
mod diagnostics;
mod export_dialog;
mod launch_login;
mod library_catalog;
mod library_tools;
mod live_speakers;
mod local_identity;
mod local_library;
mod local_review;
mod mcp_settings;
mod meeting_advisories;
mod meeting_mute;
mod microphone_test;
mod model_guide;
mod model_library;
mod notebook_actions;
mod notebook_extras;
mod onboarding;
mod playback;
mod power_bridge;
mod preferences;
mod projection_maintenance;
mod recording;
mod recording_indicator;
mod recording_indicator_native;
mod recording_links;
mod remote_inference;
mod runtime_setup;
mod runtime_updates;
mod sample_notebook;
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
        Activate,
        PlayPause,
        Previous,
        Next,
        Tab,
        BackTab,
        SaveCorrection,
        RunLibrarySearch,
        SaveDetails,
        SubmitQuestion,
        SaveCollection,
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
    agenda: agenda::Agenda,
    appearance: AppearanceSettings,
    notebook_tab: workspace::NotebookTab,
    overview_preview: Option<workspace::overview::OverviewPreview>,
    notebook_tab_focus: [FocusHandle; 5],
    transcript_options: bool,
    library_options: bool,
    today: bool,
    today_source_open: bool,
    nav_menu_open: bool,
    library_scroll: gpui::ScrollHandle,
    settings_section: settings::Section,
    settings_advanced: bool,
    models_tools_open: bool,
    settings_tab_focus: [FocusHandle; 5],
    settings_tab_scroll: gpui::ScrollHandle,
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
    recording: recording::RecordingPanel,
    microphone_test: microphone_test::MicrophoneTest,
    recording_indicator: recording_indicator::IndicatorHost,
    recording_links: recording_links::LinkState,
    meeting_advisories: meeting_advisories::MeetingAdvisories,
    meeting_mute: meeting_mute::MeetingMuteReminder,
    speakers: speakers::SpeakerPanel,
    assistant: assistant::AssistantPanel,
    assistant_queue: assistant_queue::AssistantQueue,
    listing_summaries: summary_list::ListingSummaries,
    remote_inference: remote_inference::Settings,
    remote_editor: Option<remote_inference::Editor>,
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
        let (preferences, status) = match preferences::Preferences::load() {
            Ok(preferences) => (preferences, String::new()),
            Err(error) => (
                preferences::Preferences::default(),
                appearance::UiLanguage::System.resolve().pick(
                    format!("Could not read the app settings. {error}"),
                    format!("Impossible de lire les paramètres de l’application. {error}"),
                ),
            ),
        };
        let focus = cx.focus_handle();
        let playback_seek = cx.new(|cx| {
            text_entry::TextEntry::localized(
                cx.focus_handle(),
                "Elapsed time, for example 03:25",
                "Temps écoulé, par exemple 03:25",
            )
        });
        let library_filter_input = cx.new(|cx| {
            text_entry::TextEntry::localized(
                cx.focus_handle(),
                "Filter recordings",
                "Filtrer les enregistrements",
            )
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
                    appearance.language.resolve().pick(
                        format!("Could not apply screen sharing protection. {error}"),
                        format!("Impossible d’appliquer la protection du partage d’écran. {error}"),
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
            overview_preview: None,
            notebook_tab_focus: std::array::from_fn(|_| cx.focus_handle()),
            transcript_options: false,
            library_options: false,
            today: true,
            today_source_open: false,
            nav_menu_open: false,
            library_scroll: gpui::ScrollHandle::new(),
            settings_section: settings::Section::General,
            settings_advanced: false,
            models_tools_open: false,
            settings_tab_focus: std::array::from_fn(|_| cx.focus_handle()),
            settings_tab_scroll: gpui::ScrollHandle::new(),
            chrome_setup: Default::default(),
            onboarding: preferences
                .onboarding_progress
                .as_ref()
                .map(onboarding::Onboarding::resume)
                .or_else(|| onboarding::first_run().then(onboarding::Onboarding::default)),
            consent_notice: preferences.consent_notice.clone(),
            settings_open: false,
            model_library: Default::default(),
            main_window: window.window_handle(),
            exclude_app_windows_from_capture: exclude,
            capture_privacy_message,
            runtime_updates: runtime_updates::Manager::new(preferences.runtime_updates.clone()),
            app_updates: app_updates::AppUpdates::new(preferences.app_updates.clone()),
            diagnostics: diagnostics::Diagnostics::load(),
            projection_maintenance: Default::default(),
            catalog_monitor: None,
            login_item: Default::default(),
            mcp_settings: Default::default(),
            _observe_appearance: observe_appearance,
            agenda: agenda::Agenda::new(cx),
            system_tray: None,
            system_power: power_bridge::PowerBridge::new().ok(),
            quit_after_saving: false,
            notebook: None,
            playback: None,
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
            recording: recording::RecordingPanel::from_preferences(&preferences),
            microphone_test: Default::default(),
            recording_indicator: recording_indicator::IndicatorHost::new(
                preferences.recording_indicator,
            ),
            recording_links: recording_links::LinkState::new(preferences.recording_link_auto_start),
            meeting_advisories: meeting_advisories::MeetingAdvisories::new(
                preferences.meeting_detection.clone(),
                window.window_handle(),
                cx,
            ),
            meeting_mute: meeting_mute::MeetingMuteReminder::new(
                preferences.meeting_mute_reminders.unwrap_or(true),
            ),
            speakers: speakers::SpeakerPanel::new(preferences.automatic_speakers.unwrap_or(true)),
            assistant: assistant::AssistantPanel::from_preferences(&preferences),
            assistant_queue: Default::default(),
            listing_summaries: Default::default(),
            local_setup: runtime_setup::LocalSetup::from_preferences(&preferences),
            remote_inference: preferences.remote_inference,
            remote_editor: None,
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
        self.start_workspace_services(cx);
        self.load_open_folder(requested, cx);
    }

    fn start_workspace_services(&mut self, cx: &mut Context<Self>) {
        // A returning session skips the hardware and model checks on the welcome screen.
        if !self.recording.model_guide.scan_ready() {
            self.recording.engines.refresh(cx);
            self.scan_models(cx);
            self.refresh_local_setup(cx);
        }
        self.start_diagnostics(cx);
        self.check_for_updates_at_startup(cx);
        self.start_calendar_refreshes(cx);
        self.refresh_drive_backup_jobs(cx);
    }

    fn open_folder_from_launch(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.onboarding {
            draft.requested = Some(path);
            return;
        }
        if self.folder_context_busy() || self.editing_notebook() || self.app_updates.applying() {
            self.status = language(cx)
                .pick(
                    "Finish the current task before opening another folder.",
                    "Terminez la tâche en cours avant d’ouvrir un autre dossier.",
                )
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
                .pick(
                    "Save or cancel the edit before opening another notebook.",
                    "Enregistrez ou annulez la modification avant d’ouvrir un autre carnet.",
                )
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
                    .pick(
                        "Open a session or Sonafolio library folder",
                        "Ouvrir un enregistrement ou un dossier de bibliothèque Sonafolio",
                    )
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
                            .pick(
                                "The system folder picker could not be opened.",
                                "Impossible d’ouvrir le sélecteur de dossiers.",
                            )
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
                if let Some(root) = self.notebook_library_path() {
                    self.remember_backup_library(&root);
                }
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
                self.remember_backup_library(library.root());
                self.local_library = Some(*library);
                self.refresh_today_commitments(cx);
                self.search_local_library(cx);
                self.refresh_listing_summaries(cx);
            }
            Err(error) => {
                self.note_io_error(diagnostics::Operation::OpenFolder, &error);
                self.status = language(cx).pick(
                    format!("Could not open the folder. {error}"),
                    format!("Impossible d’ouvrir le dossier. {error}"),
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
            self.notebook_tab = workspace::NotebookTab::Notes;
            self.transcript_options = false;
        }
        self.overview_preview = None;
        self.speakers.reset_view();
        self.slide_index = None;
        self.notebook_extras = None;
        self.notes_editor = None;
        self.correction_editor = None;
        self.transcript_batch = None;
        self.spelling_review = None;
        self.details_editor = None;
        self.playback = None;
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
            .pick(
                "Verifying and opening the shared notebook…",
                "Vérification et ouverture du carnet partagé…",
            )
            .into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async move {
                let staging = tempfile::tempdir()?;
                let path = staging.path().join("notebook");
                folder.open()?.materialize(item, revision_id, &path)?;
                let notebook = Notebook::open(&path)?;
                Ok::<_, io::Error>((staging, notebook))
            }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok((staging, notebook)) => {
                        reader.show_notebook(notebook);
                        reader.snapshot = Some(staging);
                        reader.shared_revision = Some(revision);
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound =>
                        reader.status = language(cx).pick("Some shared files are pending. Let Google Drive finish syncing, then open the revision again.", "Certains fichiers partagés sont en attente. Laissez Google Drive terminer la synchronisation, puis rouvrez la version.").into(),
                    Err(error) => reader.status = language(cx).pick(format!("Could not verify the shared notebook. {error}"), format!("Impossible de vérifier le carnet partagé. {error}")),
                }
                cx.notify();
            });
        }).detach();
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
        self.status = language(cx)
            .pick(
                "Publishing the chosen revision…",
                "Publication de la version choisie…",
            )
            .into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async move {
                let library = folder.open()?;
                library.resolve(item, chosen, &reviewed)
                    .map(|revision| (revision.revision_id, library.session_catalog().ok()))
            }).await;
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
                        reader.status = language(cx).pick("Choice saved in the shared folder. Earlier revisions are available for recovery.", "Choix enregistré dans le dossier partagé. Les versions précédentes restent disponibles.").into();
                    }
                    Err(error) => reader.status = language(cx).pick(format!("Could not choose this revision. {error}"), format!("Impossible de choisir cette version. {error}")),
                }
                cx.notify();
            });
        }).detach();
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
                self.status = language(cx).pick(
                    format!("Could not seek retained audio. {error}"),
                    format!("Impossible de déplacer la lecture audio. {error}"),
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
                self.status = language(cx).pick(
                    format!("Could not play the retained audio. {error}"),
                    format!("Impossible de lire l’audio enregistré. {error}"),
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
        self.sync_library_catalog(cx);
        self.prepare_onboarding_name(cx);
        self.sync_overview(cx);
        self.focus_correction(window, cx);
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
        let compact = width < px(1010.);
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
                    language(cx)
                        .pick("New recording", "Enregistrer l’audio")
                        .into(),
                    Reader::show_recording_setup,
                    cx,
                ));
            }
        }
        if navigating && self.shared_revision.is_some() {
            heading = heading.child(button(
                "shared-back",
                language(cx)
                    .pick("Back to shared notebooks", "Retour aux carnets partagés")
                    .into(),
                Self::show_shared_library,
                cx,
            ));
        }
        if self.can_open_saved_recording() {
            heading = heading.child(button(
                "open-saved-recording",
                language(cx)
                    .pick("Open saved recording", "Ouvrir l’enregistrement sauvegardé")
                    .into(),
                Reader::open_saved_recording,
                cx,
            ));
        }
        let mut body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .children(self.render_chrome_pairing(cx));
        if let Some(draft) = &self.onboarding {
            body = body.child(self.render_onboarding(
                draft,
                window.viewport_size().width < px(710.),
                cx,
            ));
        } else if let Some(target) = &self.trash_target {
            body = body.child(self.render_trash_confirmation(target, cx));
        } else if self.settings_open {
            body = if self.app_updates.applying() {
                body.child(self.render_update_status(cx))
            } else if self.model_library.open {
                body.child(self.render_model_library(cx))
            } else {
                body.child(self.render_settings(cx))
            };
        } else if self.recording.visible {
            body = body.child(self.recording.render(self, cx));
        } else if self.assistant.visible() {
            body = body.child(self.assistant.render(
                &self.local_setup,
                &self.remote_inference.assistant,
                cx,
            ));
        } else if let Some(extras) = &self.notebook_extras {
            body = body.child(extras.render(
                &self.local_setup,
                &self.assistant,
                &self.remote_inference.assistant,
                cx,
            ));
        } else if let Some(chat) = self.chat.as_ref().filter(|chat| chat.visible()) {
            body = body.child(chat.render(
                self.assistant.enabled,
                &self.local_setup,
                &self.remote_inference.assistant,
                cx,
            ));
        } else if let Some(dialog) = &self.export_dialog {
            body = body.child(dialog.render(cx));
        } else if let Some(dialog) = &self.shared_publish {
            body = body.child(dialog.render(self.loading, cx));
        } else if let Some(editor) = &self.details_editor {
            body = body.child(editor.render(self.notebook.as_ref(), cx));
        } else if self.tools.is_some() {
            body = body.child(self.render_library_tools(cx));
        } else if let Some(book) = &self.notebook {
            let entity = cx.entity();
            body = body.child(self.notebook_header(book, narrow, cx));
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
                        body = body.child(self.notebook_overview(book, cx));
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
                                language(cx)
                                    .pick(
                                        "Publish to shared folder",
                                        "Publier dans le dossier partagé",
                                    )
                                    .into(),
                                Reader::publish_shared_copy,
                                cx,
                            ));
                        } else if self.shared_revision.is_some() {
                            controls = controls.child(button(
                                "share-copy",
                                language(cx)
                                    .pick(
                                        "Get a local working copy",
                                        "Obtenir une copie de travail locale",
                                    )
                                    .into(),
                                Reader::download_shared_copy,
                                cx,
                            ));
                        }
                        controls = controls.child(button(
                            "share-notebook-zip",
                            language(cx)
                                .pick("Share notebook…", "Partager le carnet…")
                                .into(),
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
                        .child(language(cx).pick(
                            "This notebook has conflicting revisions.",
                            "Plusieurs versions de ce carnet sont en conflit.",
                        ))
                        .child(button(
                            "choose-revision",
                            language(cx)
                                .pick(
                                    "Make this version current",
                                    "Définir comme version actuelle",
                                )
                                .into(),
                            Reader::make_revision_current,
                            cx,
                        )),
                );
            }
            body = body.child(controls);
            if !editing && tab == workspace::NotebookTab::Transcript {
                if book.transcript.is_empty() {
                    body = body.child(div().pt_4().child(language(cx).pick(
                        "This notebook has no transcript rows.",
                        "Ce carnet ne contient aucune transcription.",
                    )));
                } else {
                    let rows = list(self.list.clone(), move |index, _, cx| {
                        let reader = entity.read(cx);
                        let book = reader.notebook.as_ref().unwrap();
                        let row = &book.transcript[index];
                        let locale = language(cx);
                        let label = speakers::speaker_label(row, locale);
                        let title = if row.timing_unavailable {
                            format!(
                                "{} · {label}",
                                locale.pick("Time unavailable", "Sans horodatage")
                            )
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
                        .then(|| book.meeting_cues.line(row.start_ms, row.end_ms))
                        .flatten()
                        .map(|cue| speakers::transcript_cue(cue, locale));
                        let description = match &cue {
                            Some(cue) => format!("{title}. {}. {cue}", row.text),
                            None => format!("{title}. {}", row.text),
                        };
                        let weak = entity.downgrade();
                        let click = weak.clone();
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
            let heading = language(cx).pick("Shared notebooks", "Carnets partagés");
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
                            .text_2xl()
                            .child(heading),
                    )
                    .child(button(
                        "refresh-shared-notebooks",
                        language(cx).pick("Refresh", "Actualiser").into(),
                        Reader::refresh_shared_library,
                        cx,
                    )),
            );
            if shared.pending_items > 0 {
                let count = shared.pending_items;
                let notice = language(cx).pick(
                    format!("{count} shared notebooks could not be read. Refresh after Google Drive finishes syncing."),
                    format!("Impossible de lire {count} carnets partagés. Actualisez après la synchronisation Google Drive."),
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
                body = body.child(div().pt_4().child(language(cx).pick(
                    "Finished notebooks will appear here after publication.",
                    "Les carnets terminés apparaîtront ici après leur publication.",
                )));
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
                            language(cx).pick(
                                format!("{title} · Conflicting revision {id}"),
                                format!("{title} · Version en conflit {id}"),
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
                div().flex().flex_col().items_start().gap_3()
                    .text_color(palette.muted)
                    .pt_6()
                    .child(language(cx).pick("Open a session, local recordings folder, or shared library.", "Ouvrez un carnet, un dossier d’enregistrements local ou une bibliothèque partagée."))
                    .child(self.sample_notebook_button(cx)),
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
        let saved =
            self.status == language(cx).pick("Recording saved.", "Enregistrement sauvegardé.");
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
            .when(narrow, |s| s.flex_col())
            .when(!narrow, |s| s.flex_row())
            .size_full()
            .font_family(workspace::BODY)
            .text_size(px(15.))
            .bg(palette.background)
            .text_color(palette.text)
            .when(self.onboarding.is_none() && !narrow, |root| {
                root.child(self.workspace_rail(navigating, compact, cx))
            })
            .when(self.onboarding.is_none() && narrow, |root| {
                root.child(self.mobile_navigation(navigating, cx))
            })
            .child(content)
    }
}

impl Reader {
    fn sample_notebook_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        button(
            "open-sample-notebook",
            language(cx)
                .pick(
                    "Try a bilingual sample notebook",
                    "Essayer un carnet exemple bilingue",
                )
                .into(),
            Reader::open_sample_notebook,
            cx,
        )
    }
}

fn button<F>(
    id: impl Into<gpui::ElementId>,
    label: String,
    activate: F,
    cx: &mut Context<Reader>,
) -> gpui::Stateful<gpui::Div>
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    styled_button(id, label, false, activate, cx)
}

fn secondary_button<F>(
    id: impl Into<gpui::ElementId>,
    label: String,
    activate: F,
    cx: &mut Context<Reader>,
) -> gpui::Stateful<gpui::Div>
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    styled_button(id, label, true, activate, cx)
}

fn styled_button<F>(
    id: impl Into<gpui::ElementId>,
    label: String,
    secondary: bool,
    activate: F,
    cx: &mut Context<Reader>,
) -> gpui::Stateful<gpui::Div>
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    let palette = colors(cx);
    workspace::action(id, label.clone(), activate, cx)
        .flex()
        .self_start()
        .max_w_full()
        .items_center()
        .justify_center()
        .text_sm()
        .font_weight(gpui::FontWeight::MEDIUM)
        .rounded_md()
        .px_3()
        .py_2()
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
        .child(label)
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
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--verify-google-oauth"))
    {
        let configured = sonafolio_google::GoogleClient::has_packaged_credentials();
        if !configured {
            eprintln!("This binary lacks a valid packaged Google Desktop OAuth client.");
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
        text_entry::bind_keys(cx);
        text_entry::multiline::bind_keys(cx);
        #[cfg(target_os = "macos")]
        {
            cx.bind_keys([KeyBinding::new("cmd-h", HideSonafolio, None)]);
            cx.on_action(|_: &HideSonafolio, cx| cx.defer(|cx| cx.hide()));
        }
        cx.bind_keys([
            KeyBinding::new("tab", Tab, Some("Notebook")),
            KeyBinding::new("shift-tab", BackTab, Some("Notebook")),
            KeyBinding::new("enter", Activate, Some("Notebook")),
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
                if cfg!(target_os = "macos") {
                    "cmd-shift-m"
                } else {
                    "ctrl-shift-m"
                },
                ToggleRecordingMicrophone,
                Some("RecordingControls"),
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
                show: !cfg!(windows),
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
            |window, cx| {
                cx.new(|cx| {
                    let mut reader = Reader::new(window, cx);
                    reader.install_system_tray(window, cx);
                    reader.open_at_startup(path, cx);
                    reader.monitor_recording_links(link_receiver, cx);
                    reader.monitor_meeting_apps(cx);
                    reader.monitor_meeting_mute(cx);
                    reader
                })
            },
        );
        match opened {
            Err(error) => {
                eprintln!("Could not open Sonafolio: {error:#}");
                cx.quit();
            }
            Ok(handle) => {
                #[cfg(windows)]
                tray_integration::activate_main_window(handle.into(), cx);
                #[cfg(not(windows))]
                {
                    let _ = handle;
                    cx.activate(true);
                }
            }
        }
    });
}
