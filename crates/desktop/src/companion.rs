use crate::{Reader, appearance::language, runtime_setup::AssistantTask};
use gpui::{AppContext, Context};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sonafolio_assistant::{TranscriptLine, live};
use sonafolio_browser_bridge::{
    companion::{Command, ENDPOINT, Envelope},
    companion_origin_allowed, desktop_ipc,
};
use sonafolio_recorder::{
    Caption, CaptionSource, CaptionStatus, LiveSpeakerSpan, Phase, caption_speaker,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[cfg(target_os = "macos")]
mod material;
pub(crate) mod transcript;
pub(crate) mod ui;
mod view;

#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(no_json)]
pub(super) struct SelectTab(pub usize);

type Message = (Envelope, Instant, mpsc::SyncSender<Value>);

pub(super) fn listen() -> (Option<desktop_ipc::Service>, mpsc::Receiver<Message>) {
    let (send, receive) = mpsc::sync_channel(8);
    let listener = desktop_ipc::Service::bind_rpc(ENDPOINT, move |bytes| {
        let reply = serde_json::from_slice::<Envelope>(bytes)
            .ok()
            .and_then(|request| {
                let (reply, responses) = mpsc::sync_channel(1);
                let deadline = Instant::now() + Duration::from_millis(650);
                send.try_send((request, deadline, reply)).ok()?;
                responses.recv_timeout(Duration::from_millis(650)).ok()
            })
            .unwrap_or_else(|| error("desktop-busy"));
        serde_json::to_vec(&reply).unwrap_or_default()
    })
    .ok();
    (listener, receive)
}

#[derive(Default)]
pub(super) struct Companion {
    pub trusted: Vec<String>,
    trust_request: Option<(String, Instant)>,
    connection: Option<Connection>,
    attach_request: Option<(Connection, Instant)>,
    saved_connection: Option<Connection>,
    live: Live,
    pub edits_notes: bool,
    window: Option<gpui::WindowHandle<view::CompanionWindow>>,
    window_request: u64,
    desktop_summary: bool,
    desktop_tab: Option<view::Tab>,
    selected_prep: Option<String>,
}

struct Connection {
    owner: String,
    document: String,
    url: String,
    ticket: String,
    mode: String,
    session: Option<String>,
    opened: Instant,
    last_contact: Instant,
    created_here: bool,
    bound_once: bool,
    cancelled: bool,
    startup_deadline: Option<Instant>,
    persisted_note_revision: Option<u64>,
    last_submitted_note: Option<(u64, String)>,
    last_summary_view: Option<Instant>,
}

impl Connection {
    fn owns(&self, owner: &str, document: &str, url: &str) -> bool {
        self.owner == owner && self.document == document && self.url == url
    }

    fn provisional(&self, received_audio: bool) -> bool {
        self.created_here && self.startup_deadline.is_some() && !received_audio
    }

    fn note_receipt(&self, mut response: Value) -> Value {
        response["noteSession"] = json!(self.session);
        response["persistedRevision"] = json!(self.persisted_note_revision);
        response
    }

    fn controls_recording(&self, active_session: Option<&str>, busy: bool) -> bool {
        match active_session {
            Some(active) => {
                self.session.as_deref() == Some(active) && (self.created_here || self.bound_once)
            }
            None => self.created_here && self.session.is_none() && busy,
        }
    }
}

// Keep the evidence window fixed if transcription temporarily defers the question.
fn recent_window(rows: &[Caption], duration_ms: u64) -> Option<(u64, u64)> {
    let end = rows.iter().map(|row| row.end_ms).max()?;
    Some((end.saturating_sub(duration_ms), end))
}

#[derive(Default)]
struct Live {
    session: String,
    notes: String,
    note_revision: u64,
    cursor: [usize; 2],
    rows: Vec<Caption>,
    paragraphs: Arc<[transcript::Paragraph]>,
    speaker_spans: Arc<Vec<LiveSpeakerSpan>>,
    mic_label: Option<String>,
    recap_offset: usize,
    recap: Vec<live::Item>,
    recap_at: Option<Instant>,
    through: u64,
    // Keep notebook requests and results out of the browser question/answer payload.
    pending_notes: Option<String>,
    expanded: Option<(String, Vec<live::Item>)>,
    question: Option<String>,
    question_window: Option<(u64, u64)>,
    answer: Vec<live::Item>,
    answer_ready: bool,
    job: Option<(bool, Arc<AtomicBool>)>,
    status: Option<&'static str>,
}

impl Companion {
    pub fn with_trust(trusted: Vec<String>) -> Self {
        Self {
            trusted,
            ..Self::default()
        }
    }

    fn remember_saved(&mut self, id: &str) {
        // Keep the saved notebook link without reserving the recording slot.
        // A subsequent desktop recording needs its own tab approval.
        self.saved_connection = if self
            .connection
            .as_ref()
            .is_some_and(|connection| connection.session.as_deref() == Some(id))
        {
            self.connection.take()
        } else {
            None
        };
        if self
            .attach_request
            .as_ref()
            .is_some_and(|(connection, _)| connection.session.as_deref() == Some(id))
        {
            self.attach_request = None;
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some((_, cancel)) = &self.job {
            cancel.store(true, Ordering::Release);
        }
    }
}

fn error(status: &'static str) -> Value {
    json!({"ok": false, "status": status, "companion": 1})
}

fn ok(status: &'static str) -> Value {
    json!({"ok": true, "status": status, "companion": 1})
}

fn companion_audio_state(progress: &sonafolio_recorder::Progress) -> [&'static str; 2] {
    let health = progress.capture_health;
    if progress.phase == Phase::Paused {
        return ["paused", "paused"];
    }
    let microphone = if progress.microphone_muted || progress.microphone_device_muted {
        "mute"
    } else if health.microphone_stalled {
        "stalled"
    } else if health.microphone_silent || health.microphone_near_zero {
        "quiet"
    } else {
        "listening"
    };
    let meeting = if health.meeting_stalled {
        "stalled"
    } else if health.meeting_silent || health.meeting_near_zero {
        "quiet"
    } else if progress.levels.meeting.is_some() {
        "listening"
    } else {
        "waiting"
    };
    [microphone, meeting]
}

impl Reader {
    pub(super) fn monitor_companion(
        &self,
        receiver: mpsc::Receiver<Message>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |entity, cx| {
            loop {
                if entity
                    .update(cx, |reader, cx| {
                        for (request, deadline, reply) in receiver.try_iter().take(8) {
                            if Instant::now() <= deadline {
                                let _ = reply.try_send(reader.companion_request(request, cx));
                            }
                        }
                        reader.update_companion(cx);
                    })
                    .is_err()
                {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
        })
        .detach();
    }

    pub(super) fn chrome_owns_recording(&self) -> bool {
        self.companion
            .connection
            .as_ref()
            .is_some_and(|connection| {
                connection.controls_recording(
                    self.recording
                        .active
                        .as_ref()
                        .map(|active| active.session_id()),
                    self.recording.busy_with_audio(),
                )
            })
    }

    pub(super) fn complete_chrome_start(&mut self, cx: &mut Context<Self>) {
        let Some(connection) = self
            .companion
            .connection
            .as_mut()
            .filter(|connection| connection.created_here && connection.session.is_none())
        else {
            return;
        };
        let session = self
            .recording
            .active
            .as_ref()
            .map(|active| active.session_id().to_owned());
        if session.is_none() || connection.cancelled {
            self.companion.connection = None;
            if session.is_some() {
                self.abort_chrome_start(cx);
            }
        } else {
            connection.session = session;
            connection.startup_deadline = Some(Instant::now() + Duration::from_secs(15));
        }
    }

    fn companion_request(&mut self, envelope: Envelope, cx: &mut Context<Self>) -> Value {
        let request = envelope.request;
        if !companion_origin_allowed(&envelope.origin) || !request.valid() {
            return error("unsupported-page");
        }
        let owner = hex::encode(Sha256::digest(format!(
            "{}\0{}",
            envelope.origin, request.profile
        )));
        let trusted = self.companion.trusted.contains(&owner);
        let owns =
            |connection: &Connection| connection.owns(&owner, &request.document, &request.url);
        let authorized = |connection: &Connection| {
            owns(connection) && request.ticket.as_deref() == Some(&connection.ticket)
        };
        if matches!(request.command, Command::Hello) {
            if !trusted {
                return error("trust-required");
            }
            if let Some(connection) = [
                self.companion.connection.as_ref(),
                self.companion.saved_connection.as_ref(),
            ]
            .into_iter()
            .flatten()
            .find(|connection| owns(connection))
            {
                return json!({"ok": true, "companion": 1, "status": "connected", "ticket": connection.ticket});
            }
            if self.loading {
                return error("initializing");
            }
            let mut response = ok("ready");
            response["active"] = json!(self.recording.active.is_some());
            response["prep"] = json!(self.agenda.companion_prep(Some(&request.url), language(cx)));
            return response;
        }
        if matches!(request.command, Command::Trust) {
            if trusted {
                return ok("ready");
            }
            if self
                .companion
                .trust_request
                .as_ref()
                .is_none_or(|(key, until)| key == &owner || *until <= Instant::now())
            {
                self.companion.trust_request =
                    Some((owner, Instant::now() + Duration::from_secs(90)));
                self.show_companion_setup(cx);
            }
            return error("trust-required");
        }
        if !trusted {
            return error("trust-required");
        }
        if let Command::OpenSetup { destination } = &request.command {
            match destination.as_deref() {
                Some("agenda") => self.show_agenda(cx),
                Some("settings") => {
                    self.show_settings(cx);
                    self.settings_section = crate::settings::Section::Models;
                }
                _ => {}
            }
            self.show_companion_setup(cx);
            return ok("opened");
        }
        if let Command::Start { mode } = &request.command {
            if !matches!(mode.as_str(), "audio-only" | "slides-audio" | "slides") {
                return error("unsupported-mode");
            }
            if self.recording.active.as_ref().is_some_and(|active| {
                self.companion
                    .connection
                    .as_ref()
                    .is_some_and(|connection| {
                        connection.session.as_deref() != Some(active.session_id())
                    })
            }) {
                // A failed save can leave the preceding connection behind.
                self.companion.connection = None;
            }
            if self.companion.connection.as_ref().is_some_and(owns) {
                return ok("pending");
            }
            if self.companion.connection.is_some() && self.recording.busy_with_audio() {
                return error("another-meeting");
            }
            let connection = Connection {
                owner,
                url: request.url,
                document: request.document,
                mode: mode.clone(),
                ticket: uuid::Uuid::new_v4().simple().to_string(),
                opened: Instant::now(),
                last_contact: Instant::now(),
                created_here: self.recording.active.is_none(),
                bound_once: false,
                cancelled: false,
                startup_deadline: None,
                persisted_note_revision: None,
                last_submitted_note: None,
                session: self
                    .recording
                    .active
                    .as_ref()
                    .map(|recording| recording.session_id().to_owned()),
                last_summary_view: None,
            };
            if self.recording.active.is_some() {
                if self
                    .companion
                    .attach_request
                    .as_ref()
                    .is_none_or(|(_, until)| *until <= Instant::now())
                {
                    self.companion.attach_request =
                        Some((connection, Instant::now() + Duration::from_secs(90)));
                    self.show_companion_setup(cx);
                }
                return ok("pending");
            }
            if mode == "slides" || !self.start_chrome_companion(cx) {
                self.show_companion_setup(cx);
                return error("setup-required");
            }
            let ticket = connection.ticket.clone();
            self.companion.connection = Some(connection);
            return json!({"ok": true, "companion": 1, "status": "starting", "ticket": ticket});
        }
        if self
            .companion
            .saved_connection
            .as_ref()
            .is_some_and(authorized)
        {
            if let Some(connection) = self.companion.saved_connection.as_ref()
                && connection
                    .session
                    .as_deref()
                    .is_some_and(|id| self.recording.saving_session(id))
                && !matches!(request.command, Command::Detach)
            {
                return connection.note_receipt(ok("saving"));
            }
            match request.command {
                Command::Detach => {
                    self.companion.saved_connection = None;
                    return ok("detached");
                }
                Command::OpenNotebook => {
                    let saved = self
                        .companion
                        .saved_connection
                        .as_ref()
                        .and_then(|connection| connection.session.as_deref());
                    let already_open = saved.is_some_and(|id| {
                        self.notebook
                            .as_ref()
                            .is_some_and(|notebook| notebook.id == id)
                    });
                    if self.can_open_saved_recording() || already_open {
                        if !already_open {
                            self.open_saved_recording(cx);
                        }
                        self.show_companion_setup(cx);
                        return ok("opened");
                    }
                    return error("desktop-busy");
                }
                Command::Snapshot { .. } | Command::Heartbeat => {
                    return self
                        .companion
                        .saved_connection
                        .as_ref()
                        .unwrap()
                        .note_receipt(ok("saved"));
                }
                _ => return error("session-needed"),
            }
        }
        if !self.companion.connection.as_ref().is_some_and(authorized) {
            return error("session-needed");
        }

        let connection = self
            .companion
            .connection
            .as_mut()
            .expect("checked connection");
        connection.last_contact = Instant::now();
        if matches!(request.command, Command::Detach) {
            if connection.session.is_none() {
                connection.cancelled = true;
                return ok("detached");
            }
            let active = self
                .recording
                .active
                .as_ref()
                .filter(|active| connection.session.as_deref() == Some(active.session_id()));
            let cancel_start = active.is_some_and(|active| {
                connection.provisional(active.progress().browser_received_audio)
            });
            self.companion.connection = None;
            self.companion.selected_prep = None;
            if let Some(active) = active {
                if cancel_start {
                    self.abort_chrome_start(cx);
                } else {
                    active.revoke_companion_capture();
                }
            }
            return ok("detached");
        }
        let Some(recording) = self
            .recording
            .active
            .as_ref()
            .filter(|active| connection.session.as_deref() == Some(active.session_id()))
        else {
            return if self.recording.busy_with_audio() {
                connection.note_receipt(ok("saving"))
            } else {
                error("session-needed")
            };
        };

        let progress = recording.progress();
        if let Some(revision) = progress.persisted_note_revision {
            connection.persisted_note_revision = Some(revision);
        }
        if matches!(progress.phase, Phase::Finalizing | Phase::Transcribing) {
            return connection.note_receipt(ok("saving"));
        }
        match request.command {
            Command::Heartbeat => ok("connected"),
            Command::Bind => {
                let Some(ticket) =
                    recording.approve_companion_capture(&connection.url, &connection.mode)
                else {
                    return error("capture-unavailable");
                };
                connection.bound_once = true;
                self.close_companion(cx);
                json!({"ok": true, "companion": 1, "status": "bind", "approval": ticket, "meetingMute": true})
            }
            // Cues are observations only. A live or ambiguous control can never
            // reopen the recording microphone, even after a manual mute.
            Command::MeetingMute { muted } if connection.bound_once => {
                if let Some(local) = self.recording.microphone_for_meeting_reminder() {
                    let signal = muted.map(|muted| sonafolio_recorder::MeetingAppMute {
                        app: sonafolio_browser_bridge::provider_for(&request.url)
                            .unwrap_or("Chrome")
                            .into(),
                        state: if muted {
                            sonafolio_recorder::MeetingMicrophoneState::Muted
                        } else {
                            sonafolio_recorder::MeetingMicrophoneState::Live
                        },
                    });
                    if self.meeting_mute.observe(signal, local) {
                        self.set_recording_microphone(Some(true), cx);
                    }
                }
                ok("connected")
            }
            Command::Snapshot { cursor, summary } => {
                connection.last_summary_view = summary.then(Instant::now);
                let (rows, next) = recording.live_caption_page(cursor);
                let rows: Vec<_> = rows.into_iter().map(|row| {
                    json!({"atMs": row.start_ms, "endMs": row.end_ms, "mic": row.source == CaptionSource::Microphone,
                        "text": row.text, "speaker": caption_speaker(&progress.live_speaker_spans, row.start_ms, row.end_ms)
                            .filter(|_| row.source == CaptionSource::Meeting)})
                }).collect();
                let (notes, revision) = self.companion_notes(cx);
                let (caption_status, captions_fell_behind) = self.companion_caption_status();
                let live = &self.companion.live;
                let mut reply = json!({
                    "ok": true, "companion": 1, "status": if progress.phase == Phase::Paused { "paused" } else { "recording" },
                    "micMuted": progress.microphone_muted,
                    "micPending": progress.microphone_mute_pending || self.recording.microphone_change.is_some(),
                    "elapsed": progress.elapsed.as_millis() as u64,
                    "notes": notes, "revision": revision, "rows": rows, "cursor": next,
                    "prep": self.companion.selected_prep.clone()
                        .or_else(|| self.agenda.companion_prep(Some(&request.url), language(cx))),
                    "recap": live.recap, "through": live.through,
                    "answer": live.answer, "answered": live.answer_ready, "question": live.question,
                    "ai": live.status, "captionStatus": caption_status, "captionsFellBehind": captions_fell_behind,
                    "micName": progress.live_speakers_enabled.then(|| self.local_identity.name.trim()),
                    "speakerSpans": &progress.live_speaker_spans[progress.live_speaker_spans.len().saturating_sub(32)..],
                    "speakerStatus": self.recording.speaker_cues.live_label_status(&progress),
                    "audioState": companion_audio_state(&progress),
                });
                if let Some(connection) = &self.companion.connection {
                    reply = connection.note_receipt(reply);
                }
                reply
            }
            Command::Notes {
                before,
                after,
                revision,
            } => {
                let (current, actual_revision) = self.companion_notes(cx);
                if current != before
                    || revision != actual_revision
                    || !self.apply_companion_note(&before, &after, cx)
                {
                    return error("notes-conflict");
                }
                let (_, revision) = self.companion_notes(cx);
                let (Some(active), Some(input)) =
                    (&self.recording.active, self.companion_note_input())
                else {
                    return error("session-needed");
                };
                let input = input.read(cx);
                if let Err(error) = active.set_private_rich_notes_with_receipt(
                    input.value(),
                    input.formatting(),
                    Some(revision),
                ) {
                    self.status = error.to_string();
                    return crate::companion::error("notes-unavailable");
                }
                let response =
                    json!({"ok": true, "companion": 1, "status": "saved", "revision": revision});
                if let Some(connection) = &mut self.companion.connection {
                    connection.last_submitted_note = Some((revision, after));
                    return connection.note_receipt(response);
                }
                response
            }
            Command::Ask { question } => {
                if self.ask_live(question, cx) {
                    ok("queued")
                } else {
                    error("ask-unavailable")
                }
            }
            Command::Microphone { muted }
                if connection.controls_recording(Some(recording.session_id()), true)
                    && matches!(progress.phase, Phase::Recording | Phase::Paused) =>
            {
                self.set_recording_microphone(Some(muted), cx);
                ok("connected")
            }
            Command::Pause if progress.phase == Phase::Recording => {
                connection.startup_deadline = None;
                self.pause_or_resume(cx);
                ok("paused")
            }
            Command::Resume if progress.phase == Phase::Paused => {
                self.pause_or_resume(cx);
                ok("resuming")
            }
            Command::Stop => {
                connection.startup_deadline = None;
                self.stop_from_companion(cx);
                ok("saving")
            }
            _ => error("unsupported-command"),
        }
    }

    fn show_companion_setup(&self, cx: &mut Context<Self>) {
        let main = self.main_window;
        cx.defer(move |cx| crate::tray_integration::activate_main_window(main, cx));
        cx.notify();
    }

    pub(super) fn revoke_companion(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = &self.recording.active {
            active.revoke_companion_capture();
            if self
                .companion
                .connection
                .as_ref()
                .is_some_and(|connection| {
                    connection.session.as_deref() == Some(active.session_id())
                        && connection.provisional(active.progress().browser_received_audio)
                })
            {
                self.abort_chrome_start(cx);
            }
        }
        let pending_start = self.recording.active.is_none()
            && self.recording.busy_with_audio()
            && self
                .companion
                .connection
                .as_ref()
                .is_some_and(|connection| connection.created_here && connection.session.is_none());
        if pending_start {
            if let Some(connection) = &mut self.companion.connection {
                connection.cancelled = true;
            }
        } else {
            self.companion.connection = None;
        }
        self.companion.saved_connection = None;
        self.companion.trusted.clear();
        self.companion.trust_request = None;
        self.companion.attach_request = None;
        self.save_preferences();
        cx.notify();
    }

    fn companion_notes(&mut self, cx: &Context<Self>) -> (String, u64) {
        let current = self
            .companion_note_input()
            .map(|input| input.read(cx).value().to_owned())
            .unwrap_or_default();
        let live = &mut self.companion.live;
        if live.notes != current {
            live.notes.clone_from(&current);
            live.note_revision = live.note_revision.saturating_add(1);
        }
        (current, live.note_revision)
    }

    fn companion_caption_status(&self) -> (&'static str, bool) {
        if self.recording.deferred && self.recording.active.is_some() {
            return ("capture-deferred", false);
        }
        let Some(snapshot) = self
            .recording
            .active
            .as_ref()
            .and_then(|active| active.captions())
        else {
            return ("captions-unavailable", false);
        };
        let status = match snapshot.status {
            CaptionStatus::Degraded => "caption-gaps",
            CaptionStatus::Paused => "captions-paused",
            _ => "captions-live",
        };
        (status, snapshot.dropped_windows > 0)
    }

    pub(crate) fn can_use_companion_prep(&self) -> bool {
        self.companion.connection.is_some() && self.recording.has_recording_controls()
    }

    pub(crate) fn use_selected_companion_prep(&mut self, cx: &mut Context<Self>) {
        if self.can_use_companion_prep() {
            self.companion.selected_prep = self.agenda.companion_prep(None, language(cx));
            cx.notify();
        }
    }

    pub(super) fn remember_companion_note_receipt(&mut self) {
        if let (Some(active), Some(connection)) =
            (&self.recording.active, &mut self.companion.connection)
            && connection.session.as_deref() == Some(active.session_id())
            && let Some(revision) = active.progress().persisted_note_revision
        {
            connection.persisted_note_revision = Some(revision);
        }
    }

    pub(super) fn forget_failed_companion(&mut self, id: &str) {
        if self
            .companion
            .saved_connection
            .as_ref()
            .and_then(|c| c.session.as_deref())
            == Some(id)
        {
            self.companion.saved_connection = None;
        }
    }

    pub(super) fn park_companion(&mut self, id: &str, notes: &str) {
        if let Some(connection) = &mut self.companion.connection
            && connection.session.as_deref() == Some(id)
            && let Some((revision, submitted)) = &connection.last_submitted_note
            && submitted == notes
        {
            connection.persisted_note_revision = Some(*revision);
        }
        self.companion.remember_saved(id);
        self.companion.selected_prep = None;
        self.companion.desktop_tab = None;
        self.companion.desktop_summary = false;
        self.companion.edits_notes = false;
    }

    fn update_companion(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.recording.active.as_ref() else {
            if !self.recording.busy_with_audio() {
                if self.companion.connection.as_ref().is_some_and(|conn| {
                    conn.session.is_some() || conn.opened.elapsed() > Duration::from_secs(5)
                }) {
                    self.companion.connection = None;
                }
                if !self.companion.live.session.is_empty() {
                    self.companion.live = Live::default();
                    cx.notify();
                }
            }
            return;
        };
        let progress = active.progress();
        if let Some(connection) = &mut self.companion.connection
            && connection.session.as_deref() == Some(active.session_id())
        {
            if progress.browser_received_audio {
                connection.startup_deadline = None;
            }
            if let Some(revision) = progress.persisted_note_revision {
                connection.persisted_note_revision = Some(revision);
            }
            let startup_expired = connection.provisional(progress.browser_received_audio)
                && connection
                    .startup_deadline
                    .is_some_and(|deadline| deadline <= Instant::now());
            if startup_expired || connection.last_contact.elapsed() > Duration::from_secs(18) {
                active.revoke_companion_capture();
                self.companion.connection = None;
                if startup_expired {
                    self.abort_chrome_start(cx);
                }
                return;
            }
        }
        let id = active.session_id();
        if self.companion.live.session != id {
            self.companion.live = Live::default();
            self.companion.live.session = id.to_owned();
        }
        if self.companion.window.is_none()
            && self.companion.connection.is_none()
            && self.companion.live.job.is_none()
        {
            return;
        }
        let assistant_busy = self.assistant_queue.running() || self.speaker_detection_running();
        let live = &mut self.companion.live;
        let (rows, next) = active.live_caption_page(live.cursor);
        let progress = active.progress();
        let mic_label = progress
            .live_speakers_enabled
            .then(|| self.local_identity.name.trim().to_owned());
        if next != live.cursor
            || !Arc::ptr_eq(&live.speaker_spans, &progress.live_speaker_spans)
            || mic_label != live.mic_label
        {
            live.cursor = next;
            live.rows.extend(rows);
            live.speaker_spans = progress.live_speaker_spans.clone();
            live.mic_label = mic_label;
            live.paragraphs =
                transcript::paragraphs(&live.rows, &live.speaker_spans, live.mic_label.as_deref())
                    .into();
            cx.notify();
        }
        let show_summary = self.companion.desktop_summary
            || self
                .companion
                .connection
                .as_ref()
                .and_then(|conn| conn.last_summary_view)
                .is_some_and(|last| last.elapsed() < Duration::from_secs(3));
        let backlog = active.pending_live_caption_windows() > 1;
        if let Some((question, cancel)) = &live.job {
            if backlog
                || progress.phase != Phase::Recording
                || (!question
                    && (!show_summary || live.question.is_some() || live.pending_notes.is_some()))
            {
                cancel.store(true, Ordering::Release);
            }
            return;
        }
        if progress.phase != Phase::Recording || backlog || live.rows.is_empty() || assistant_busy {
            return;
        }
        let ask = live.question.is_some() || live.pending_notes.is_some();
        if !ask
            && (!show_summary
                || live.rows.len() == live.recap_offset
                || live
                    .recap_at
                    .is_some_and(|last| last.elapsed() < Duration::from_secs(45)))
        {
            return;
        }
        self.run_live_assistant(cx);
    }

    fn ask_live(&mut self, question: String, cx: &mut Context<Self>) -> bool {
        let live = &mut self.companion.live;
        if question.trim().is_empty()
            || question.len() > 900
            || live.rows.is_empty()
            || live.question.is_some()
            || live.job.as_ref().is_some_and(|(ask, _)| *ask)
        {
            return false;
        }
        live.question_window = None;
        live.question = Some(question);
        live.answer.clear();
        live.answer_ready = false;
        cx.notify();
        true
    }

    fn run_live_assistant(&mut self, cx: &mut Context<Self>) {
        let live = &mut self.companion.live;
        let expanding = live.pending_notes.is_some();
        let question = live.pending_notes.take().or_else(|| live.question.take());
        let is_question = question.is_some();
        if !is_question {
            live.recap_at = Some(Instant::now());
        }
        let task = if is_question {
            AssistantTask::Question
        } else {
            AssistantTask::Summary
        };
        let Some(mut engine) = self
            .local_setup
            .live_assistant(task)
            .filter(|_| self.assistant.enabled)
        else {
            live.status = Some("companion-model-unavailable");
            cx.notify();
            return;
        };
        engine.runtime.job_timeout = Duration::from_secs(40);
        engine.runtime.attempt_timeout = super::runtime_setup::LIVE_ASSISTANT_ATTEMPT;
        let cancel = Arc::new(AtomicBool::new(false));
        live.job = Some((is_question, cancel.clone()));
        live.status = Some("companion-thinking");
        let end = if is_question {
            live.rows.len()
        } else {
            (live.recap_offset + 24).min(live.rows.len())
        };
        let start = if is_question { 0 } else { live.recap_offset };
        let window = if is_question && !expanding {
            live.question_window.take()
        } else {
            None
        };
        let rows: Vec<_> = live.rows[start..end]
            .iter()
            .filter(|row| {
                window.is_none_or(|(from, through)| row.end_ms > from && row.end_ms <= through)
            })
            .map(|row| TranscriptLine {
                at_ms: row.start_ms,
                speaker: match row.source {
                    CaptionSource::Microphone => live.mic_label.clone().unwrap_or_default(),
                    CaptionSource::Meeting => {
                        match caption_speaker(&live.speaker_spans, row.start_ms, row.end_ms) {
                            Some(sonafolio_recorder::LiveSpeaker::Known(name)) => name.clone(),
                            _ => String::new(),
                        }
                    }
                },
                text: row.text.clone(),
                marker: false,
            })
            .collect();
        let prior = if is_question {
            Vec::new()
        } else {
            live.recap.clone()
        };
        let language = self.assistant.requested_language();
        let session = live.session.clone();
        let work_cancel = cancel.clone();
        let pending_question = question.clone();
        // Give transcription first use of XDNA2 during capture. Starting another
        // FastFlowLM server can exhaust the driver's hardware contexts.
        let root = if self.recording.model_runtime()
            == sonafolio_speech::managed_runtime::Compute::FastFlowLmNpu
        {
            None
        } else {
            self.local_setup.task_accelerator(task, true)
        };
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    sonafolio_assistant::litert::run_live(
                        root.as_deref(),
                        live::Request {
                            transcript: &rows,
                            prior: &prior,
                            question: question.as_deref(),
                            language,
                            model: &engine.model,
                            sha256: engine.sha256,
                            context: sonafolio_assistant::calibration::CONTEXT,
                        },
                        &engine.runtime,
                        work_cancel,
                        expanding,
                    )
                })
                .await;
            let _ = reader.update(cx, |reader, cx| {
                let live = &mut reader.companion.live;
                if live.session != session
                    || live
                        .job
                        .as_ref()
                        .is_none_or(|(_, current)| !Arc::ptr_eq(current, &cancel))
                {
                    return;
                }
                live.job = None;
                live.status = None;
                if cancel.load(Ordering::Acquire) {
                    if is_question && reader.recording.has_recording_controls() {
                        if expanding {
                            live.pending_notes = pending_question;
                        } else {
                            live.question = pending_question;
                            live.question_window = window;
                        }
                        live.status = Some("companion-deferred");
                    }
                } else {
                    match result {
                        Ok(output) if expanding => {
                            live.expanded = pending_question.map(|text| (text, output.items));
                        }
                        Ok(output) if is_question => {
                            live.answer = output.items;
                            live.answer_ready = true;
                        }
                        Ok(output) => {
                            if !output.items.is_empty() {
                                live.recap = output.items;
                            }
                            live.through = live.through.max(output.through_ms);
                            live.recap_offset += output.consumed_rows;
                        }
                        Err(_) => live.status = Some("companion-model-failed"),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod ownership_tests {
    use super::*;

    #[test]
    fn coach_window_uses_latest_audio_across_sources_and_saturates() {
        let caption = |end_ms| Caption {
            source: CaptionSource::Meeting,
            start_ms: end_ms - 100,
            end_ms,
            text: "Bonjour".to_owned(),
            language: None,
        };
        assert_eq!(recent_window(&[], 60_000), None);
        let rows = [caption(90_000), caption(45_000)];
        assert_eq!(recent_window(&rows, 60_000), Some((30_000, 90_000)));
        assert_eq!(recent_window(&rows, 300_000), Some((0, 90_000)));
    }

    fn connection_fixture() -> Connection {
        let now = Instant::now();
        Connection {
            owner: "trusted-profile".into(),
            url: "https://meet.google.com/abc-defg-hij".into(),
            document: "document".into(),
            ticket: "ticket".into(),
            mode: "audio-only".into(),
            session: None,
            opened: now,
            last_contact: now,
            created_here: true,
            bound_once: false,
            cancelled: false,
            startup_deadline: None,
            persisted_note_revision: None,
            last_submitted_note: None,
            last_summary_view: None,
        }
    }

    #[test]
    fn chrome_owns_only_its_pending_start_or_the_session_it_started_or_bound() {
        let mut connection = connection_fixture();
        assert!(connection.controls_recording(None, true));
        assert!(!connection.controls_recording(Some("desktop"), true));
        connection.session = Some("call".into());
        assert!(connection.controls_recording(Some("call"), true));
        assert!(!connection.controls_recording(Some("another"), true));
        connection.created_here = false;
        assert!(!connection.controls_recording(Some("call"), true));
        connection.bound_once = true;
        assert!(connection.controls_recording(Some("call"), true));
    }

    #[test]
    fn the_saved_notebook_ticket_does_not_reserve_the_next_recording() {
        let mut connection = connection_fixture();
        connection.session = Some("old-meeting".into());
        let mut companion = Companion {
            connection: Some(connection),
            ..Companion::default()
        };
        companion.remember_saved("old-meeting");

        assert!(companion.connection.is_none());
        let saved = companion.saved_connection.as_ref().unwrap();
        assert_eq!(saved.ticket, "ticket");
        assert!(saved.owns("trusted-profile", "document", &saved.url));
        assert!(!saved.owns("trusted-profile", "other-tab", &saved.url));
        assert!(!saved.owns("another-profile", "document", &saved.url));
        assert!(!saved.controls_recording(Some("new-meeting"), true));
    }

    #[test]
    fn a_later_save_clears_the_previous_saved_ticket_and_its_own_stale_approval() {
        let mut saved = connection_fixture();
        saved.session = Some("old-meeting".into());
        let mut pending = connection_fixture();
        pending.session = Some("new-meeting".into());
        let mut companion = Companion {
            saved_connection: Some(saved),
            attach_request: Some((pending, Instant::now() + Duration::from_secs(90))),
            ..Companion::default()
        };
        companion.remember_saved("new-meeting");
        assert!(companion.saved_connection.is_none());
        assert!(companion.attach_request.is_none());
    }
}
