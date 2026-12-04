use super::{Reader, appearance::language, button, tray_integration::activate_main_window};
use gpui::{AnyElement, Context, Role, div, prelude::*};
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    time::{Duration, Instant},
};
use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};

const MAX_URL_BYTES: usize = 8192;
const MAX_TITLE_CHARS: usize = 120;
const MAX_QUEUE_AGE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) enum Invocation {
    Activate,
    #[serde(skip)]
    OpenPath(PathBuf),
    Start(Option<String>),
    Stop,
}

pub(super) fn is_recording_url(input: &str) -> bool {
    input.trim().split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("sonafolio")
            || scheme.eq_ignore_ascii_case("sonafolio")
            || scheme.eq_ignore_ascii_case("sonafolio-preview")
    })
}

pub(super) fn parse(input: &str) -> Option<Invocation> {
    if input.len() > MAX_URL_BYTES || !is_recording_url(input) {
        return None;
    }
    let (_, address) = input.trim().split_once("://")?;
    let address = address.split('#').next()?;
    let (path, query) = address.split_once('?').unwrap_or((address, ""));
    let (host, action) = path.split_once('/')?;
    if !host.eq_ignore_ascii_case("record") {
        return None;
    }
    let action = action.trim_end_matches('/');
    if action.eq_ignore_ascii_case("start") {
        let name = query.split('&').find_map(|parameter| {
            let (key, value) = parameter.split_once('=').unwrap_or((parameter, ""));
            let key = percent_decode_str(key).decode_utf8().ok()?;
            key.eq_ignore_ascii_case("name").then_some(value)
        });
        let name = name
            .and_then(|value| percent_decode_str(value).decode_utf8().ok())
            .as_deref()
            .and_then(sanitize_name);
        return Some(Invocation::Start(name));
    }
    action
        .eq_ignore_ascii_case("stop")
        .then_some(Invocation::Stop)
}

fn sanitize_name(input: &str) -> Option<String> {
    let allowed = |character: char| {
        matches!(
            character.general_category_group(),
            GeneralCategoryGroup::Letter | GeneralCategoryGroup::Mark
        ) || character.general_category() == GeneralCategory::DecimalNumber
            || ".,()@&'!+#-".contains(character)
    };
    let cleaned: String = input
        .chars()
        .map(|character| if allowed(character) { character } else { ' ' })
        .collect();
    let normalized = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let title: String = normalized.chars().take(MAX_TITLE_CHARS).collect();
    (!title.trim_end().is_empty()).then(|| title.trim_end().to_owned())
}

pub(super) struct QueuedInvocation {
    invocation: Invocation,
    received_at: Instant,
}

pub(super) fn channel() -> (SyncSender<QueuedInvocation>, Receiver<QueuedInvocation>) {
    mpsc::sync_channel(8)
}

pub(super) fn enqueue(sender: &SyncSender<QueuedInvocation>, invocation: Invocation) -> bool {
    sender
        .try_send(QueuedInvocation {
            invocation,
            received_at: Instant::now(),
        })
        .is_ok()
}

#[cfg(windows)]
mod windows_integration;
#[cfg(windows)]
pub(super) use windows_integration::refresh_registration;
#[cfg(any(windows, unix))]
mod activation_ipc;
#[cfg(target_os = "macos")]
pub(super) use activation_ipc::file_url;
#[cfg(any(windows, unix))]
pub(super) use activation_ipc::{forward, listen, profile_name};

#[derive(Default)]
pub(super) struct LinkState {
    pub auto_start: bool,
    pending_after_consent: Option<Invocation>,
    automatic_start_deadline: Option<Instant>,
    confirm_stop: bool,
    #[cfg(windows)]
    registration_message: String,
}

impl LinkState {
    pub fn new(auto_start: bool) -> Self {
        Self {
            auto_start,
            ..Self::default()
        }
    }

    pub fn cancel_automatic_start(&mut self) {
        self.automatic_start_deadline = None;
    }

    pub fn clear_stop_confirmation(&mut self) {
        self.confirm_stop = false;
    }
}

impl Reader {
    pub(super) fn monitor_recording_links(
        &self,
        receiver: Receiver<QueuedInvocation>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |entity, cx| {
            loop {
                let Ok(true) =
                    entity.update(cx, |reader, cx| reader.poll_recording_links(&receiver, cx))
                else {
                    return;
                };
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
        })
        .detach();
    }

    fn poll_recording_links(
        &mut self,
        receiver: &Receiver<QueuedInvocation>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.loading {
            return true;
        }
        if self.onboarding.is_none()
            && let Some(request) = self.recording_links.pending_after_consent.take()
        {
            self.handle_recording_link(request, false, cx);
        }
        for _ in 0..8 {
            match receiver.try_recv() {
                Ok(queued)
                    if matches!(
                        queued.invocation,
                        Invocation::Activate | Invocation::OpenPath(_)
                    ) || queued.received_at.elapsed() <= MAX_QUEUE_AGE =>
                {
                    self.handle_recording_link(queued.invocation, true, cx);
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    return self.recording_links.pending_after_consent.is_some();
                }
            }
        }
        true
    }

    fn handle_recording_link(
        &mut self,
        request: Invocation,
        allow_auto_start: bool,
        cx: &mut Context<Self>,
    ) {
        if self.recording_indicator.compact_is_open() {
            self.expand_recording_console(cx);
        }
        activate_main_window(self.main_window, cx);
        let locale = language(cx);
        match request {
            Invocation::Activate => {}
            Invocation::OpenPath(path) => self.open_folder_from_launch(path, cx),
            Invocation::Start(name) if self.onboarding.is_some() => {
                // A link received before acknowledgment can only prepare setup.
                self.recording_links
                    .pending_after_consent
                    .get_or_insert(Invocation::Start(name));
            }
            Invocation::Start(name) if self.recording_link_can_open_setup() => {
                self.show_recording_from_link(name.as_deref(), cx);
                self.recording_links.automatic_start_deadline = (allow_auto_start
                    && self.recording_links.auto_start)
                    .then(|| Instant::now() + MAX_QUEUE_AGE);
            }
            Invocation::Start(_) => {
                self.status = if self.recording.busy_with_audio() {
                    locale.pick(
                        "Recording or saving is already in progress.",
                        "Un enregistrement ou sa sauvegarde est déjà en cours.",
                    )
                } else {
                    locale.pick(
                        "Finish what you’re doing before opening another recording setup.",
                        "Terminez ce que vous faites avant de configurer un autre enregistrement.",
                    )
                }
                .into();
            }
            Invocation::Stop if self.recording.has_recording_controls() => {
                self.recording_links.confirm_stop = true;
            }
            Invocation::Stop if self.onboarding.is_none() => {
                self.status = locale
                    .pick(
                        "There’s no active recording to stop.",
                        "Aucun enregistrement actif à arrêter.",
                    )
                    .into();
            }
            Invocation::Stop => {}
        }
        cx.notify();
    }

    fn recording_link_can_open_setup(&self) -> bool {
        !self.settings_open
            && !self.recording.visible
            && !self.recording.busy_with_audio()
            && !self.assistant.visible()
            && !self.chat_visible()
            && self.notebook_extras.is_none()
            && self.export_dialog.is_none()
            && self.shared_publish.is_none()
            && self.trash_target.is_none()
            && !self.collection_export_running()
            && !self.editing_notebook()
            && !self.editing_collection()
            && !self.local_setup.installing()
            && !self.projection_maintenance_busy()
    }

    pub(super) fn start_prepared_recording_link(&mut self, cx: &mut Context<Self>) {
        if self
            .recording_links
            .automatic_start_deadline
            .take()
            .is_some_and(|deadline| Instant::now() <= deadline)
            && self.onboarding.is_none()
            && self.recording_links.auto_start
            && !self.settings_open
        {
            self.start_from_enabled_link(cx);
        }
    }

    pub(super) fn render_recording_link_stop(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.recording_links.confirm_stop || !self.recording.has_recording_controls() {
            return None;
        }
        let locale = language(cx);
        let label = locale.pick(
            "A shortcut asked to stop this recording.",
            "Un raccourci demande l’arrêt de cet enregistrement.",
        );
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .id("recording-link-stop")
                        .role(Role::Heading)
                        .aria_level(2)
                        .aria_label(label)
                        .child(label),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
                            "recording-link-keep",
                            locale
                                .pick("Keep recording", "Continuer l’enregistrement")
                                .into(),
                            |reader, cx| {
                                reader.recording_links.clear_stop_confirmation();
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(button(
                            "recording-link-confirm",
                            locale.pick("Confirm stop", "Confirmer l’arrêt").into(),
                            |reader, cx| {
                                if reader.recording_links.confirm_stop
                                    && reader.recording.has_recording_controls()
                                {
                                    reader.stop_recording(cx);
                                }
                            },
                            cx,
                        )),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_recording_link_settings(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !cfg!(any(windows, target_os = "macos")) {
            return None;
        }
        let locale = language(cx);
        let heading = locale.pick("Recording shortcuts", "Raccourcis d’enregistrement");
        let section = div().flex().flex_col().gap_2()
            .child(div().id("recording-links-heading").role(Role::Heading).aria_level(3).aria_label(heading).child(heading))
            .child(div().text_sm().child(locale.pick(
                "A start link normally opens recording setup. Enable automatic start only if you want external links to begin recording immediately.",
                "Un lien de démarrage ouvre normalement la configuration. Activez le démarrage automatique uniquement si vous souhaitez que des liens externes lancent immédiatement l’enregistrement.",
            )))
            .child(button("recording-link-auto-start", if self.recording_links.auto_start {
                locale.pick("Automatic start from links · On", "Démarrage automatique par lien · Activé")
            } else {
                locale.pick("Automatic start from links · Off", "Démarrage automatique par lien · Désactivé")
            }.into(), |reader, cx| {
                reader.recording_links.auto_start = !reader.recording_links.auto_start;
                reader.save_preferences();
                cx.notify();
            }, cx));
        #[cfg(windows)]
        let section = section
            .child(button(
                "register-recording-links",
                locale
                    .pick(
                        "Register sonafolio:// links",
                        "Enregistrer les liens sonafolio://",
                    )
                    .into(),
                |reader, cx| {
                    let locale = language(cx);
                    reader.recording_links.registration_message =
                        if windows_integration::register().is_ok() {
                            locale.pick(
                                "Recording shortcuts registered for this Windows account.",
                                "Raccourcis d’enregistrement enregistrés pour ce compte Windows.",
                            )
                        } else {
                            locale.pick(
                                "Windows could not register the recording shortcuts.",
                                "Windows n’a pas pu enregistrer les raccourcis d’enregistrement.",
                            )
                        }
                        .into();
                    cx.notify();
                },
                cx,
            ))
            .when(
                !self.recording_links.registration_message.is_empty(),
                |section| {
                    let message = self.recording_links.registration_message.clone();
                    section.child(
                        div()
                            .id("recording-link-registration")
                            .role(Role::Status)
                            .aria_label(message.clone())
                            .child(message),
                    )
                },
            );
        Some(section.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compatible_recording_shortcuts_and_sanitizes_the_first_name() {
        assert_eq!(parse("sonafolio://record/stop"), Some(Invocation::Stop));
        assert_eq!(
            parse(
                " Sonafolio://Record/Start/?n%61me=Cafe%CC%81%20M%C3%BCller+%E6%9D%B1%E4%BA%AC&name=ignored "
            ),
            Some(Invocation::Start(Some("Cafe\u{301} Müller+東京".into())))
        );
        assert_eq!(
            parse("sonafolio-preview://record/start?name=..%2F..%2Fx%0A%22y"),
            Some(Invocation::Start(Some(".. .. x y".into())))
        );
        assert_eq!(
            parse("sonafolio://record/start?name=%2F%2F%2F"),
            Some(Invocation::Start(None))
        );
        assert_eq!(
            parse("sonafolio://record/stop?name=ignored"),
            Some(Invocation::Stop)
        );
        assert_eq!(
            parse(&format!(
                "sonafolio://record/start?name={}",
                "é".repeat(130)
            )),
            Some(Invocation::Start(Some("é".repeat(120))))
        );
    }

    #[test]
    fn only_recording_start_and_stop_are_allowed() {
        for url in [
            "sonafolio://record/pause",
            "sonafolio://record/start/extra",
            "sonafolio://user@record/stop",
            "sonafolio://record:123/stop",
            "http://record/stop",
            "sonafolio://export/stop",
            "sonafolio://record",
        ] {
            assert_eq!(parse(url), None);
        }
        assert_eq!(
            parse(&format!(
                "sonafolio://record/start?name={}",
                "x".repeat(MAX_URL_BYTES)
            )),
            None
        );
    }
}
