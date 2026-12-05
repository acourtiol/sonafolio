//! Device-local configuration and explicit routing for remote assistant or re-transcription work.

use super::{
    Reader,
    appearance::{Language as UiLanguage, colors, language},
    button, credential_store,
    preferences::preference_file,
    runtime_setup::{AssistantEngine, AssistantTask},
    text_entry::TextEntry,
};
use gpui::{Context, Entity, Role, Subscription, div, prelude::*};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sonafolio_assistant::{SummaryError, SummaryRuntime};
use sonafolio_inference::{Endpoint, Error};
use std::{io, path::Path};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Work {
    Assistant,
    Transcription,
}

impl Work {
    fn title(self, locale: UiLanguage) -> &'static str {
        match self {
            Self::Assistant => locale.text("remote-assistant"),
            Self::Transcription => locale.text("remote-re-transcription"),
        }
    }

    fn explanation(self, locale: UiLanguage) -> &'static str {
        match self {
            Self::Assistant => locale.text("send-transcript-excerpts-questions-and-recap-material"),
            Self::Transcription => locale.text("offer-a-server-for-individual-re-transcription"),
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Settings {
    pub assistant: Route,
    pub transcription: Route,
}

impl Settings {
    fn route(&self, work: Work) -> &Route {
        match work {
            Work::Assistant => &self.assistant,
            Work::Transcription => &self.transcription,
        }
    }

    fn set(&mut self, work: Work, route: Route) {
        match work {
            Work::Assistant => self.assistant = route,
            Work::Transcription => self.transcription = route,
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Route {
    pub enabled: bool,
    address: String,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    credential_id: Option<Uuid>,
}

impl Route {
    pub fn endpoint(&self) -> Result<Endpoint, sonafolio_inference::Error> {
        Endpoint::new(&self.address, &self.model, None)
    }

    fn key_name(&self, work: Work) -> io::Result<Option<String>> {
        let Some(id) = self.credential_id else {
            return Ok(None);
        };
        let path = preference_file().ok_or_else(|| {
            io::Error::other("Could not locate the device settings for this key.")
        })?;
        let endpoint = self.endpoint().map_err(io::Error::other)?;
        Ok(Some(credential_name(&path, work, endpoint.base(), id)))
    }

    pub fn resolve(
        &self,
        work: Work,
        model_override: Option<&str>,
        locale: UiLanguage,
    ) -> Result<Endpoint, String> {
        let model = model_override
            .filter(|model| !model.trim().is_empty())
            .unwrap_or(&self.model);
        if work == Work::Transcription && model.trim().is_empty() {
            return Err(locale.text("enter-the-name-of-the-server-s").into());
        }
        validate_route(&self.address, model, locale)?;
        let key = self
            .key_name(work)
            .map_err(|error| vault_error(locale, &error))?
            .map(|name| {
                credential_store::load(&name)
                    .map_err(|error| vault_error(locale, &error))?
                    .ok_or_else(|| locale.text("the-api-key-is-missing-from-this").to_owned())
            })
            .transpose()?;
        Endpoint::new(&self.address, model, key).map_err(|error| transport_error(&error, locale))
    }
}

fn credential_name(path: &Path, work: Work, base: &str, id: Uuid) -> String {
    let mut hash = Sha256::new();
    hash.update(match work {
        Work::Assistant => b"assistant\0".as_slice(),
        Work::Transcription => b"transcription\0".as_slice(),
    });
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(base.as_bytes());
    hash.update(id.as_bytes());
    hex::encode(hash.finalize())
}

fn validate_route(address: &str, model: &str, locale: UiLanguage) -> Result<Endpoint, String> {
    Endpoint::new(address, model, None)
        .map_err(|_| locale.text("enter-a-full-https-or-http-server").into())
}

fn vault_error(locale: UiLanguage, error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::Unsupported {
        locale
            .text("this-platform-has-no-supported-operating-system")
            .into()
    } else {
        locale.message(
            "the-operating-system-credential-vault-reported-an",
            &[("error", (error).to_string())],
        )
    }
}

pub(super) enum AssistantTarget {
    Local(AssistantEngine),
    Remote(Route),
}

impl AssistantTarget {
    pub fn prepare(self, locale: UiLanguage) -> Result<AssistantEngine, SummaryError> {
        match self {
            Self::Local(engine) => Ok(engine),
            Self::Remote(route) => {
                let endpoint = route
                    .resolve(Work::Assistant, None, locale)
                    .map_err(SummaryError::Invalid)?;
                Ok(AssistantEngine {
                    runtime: SummaryRuntime::remote(endpoint)?,
                    model: Default::default(),
                    sha256: None,
                })
            }
        }
    }
}

pub(super) struct Editor {
    work: Work,
    address: Entity<TextEntry>,
    model: Entity<TextEntry>,
    key: Entity<TextEntry>,
    _observe_address: Subscription,
    clear_key: bool,
    message: String,
}

impl Reader {
    pub(super) fn assistant_target(
        &self,
        task: AssistantTask,
        locale: UiLanguage,
    ) -> Result<AssistantTarget, &'static str> {
        if !self.assistant.enabled {
            return Err(super::assistant::disabled_message(locale));
        }
        if self.assistant_testing() {
            return Err(locale.text("wait-for-the-local-model-test-to"));
        }
        let route = &self.remote_inference.assistant;
        if route.enabled {
            Ok(AssistantTarget::Remote(route.clone()))
        } else {
            self.local_setup
                .assistant(task)
                .map(AssistantTarget::Local)
                .ok_or_else(|| locale.text("set-up-the-local-assistant-first"))
        }
    }

    pub(super) fn render_remote_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut section = div()
            .id("remote-inference-settings")
            .flex()
            .flex_col()
            .gap_3();
        for work in [Work::Assistant, Work::Transcription] {
            section = section.child(self.render_remote_connection(work, cx));
        }
        section
    }

    fn render_remote_connection(&self, work: Work, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let current = self.remote_inference.route(work);
        let summary = if current.enabled {
            current.endpoint().map_or_else(
                |_| locale.text("server-address-needed").into(),
                |endpoint| endpoint.origin().to_owned(),
            )
        } else {
            locale.text("this-computer").into()
        };
        let mut area = div()
            .id(("remote-connection", work as usize))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(colors(cx).surface)
            .child(
                div()
                    .id(("remote-heading", work as usize))
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(work.title(locale))
                    .child(work.title(locale)),
            )
            .child(div().text_sm().child(work.explanation(locale)));
        let Some(editor) = self
            .remote_editor
            .as_ref()
            .filter(|editor| editor.work == work)
        else {
            return area.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(summary)
                    .child(button(
                        ("configure-remote", work as usize),
                        match (work, current.enabled) {
                            (Work::Assistant, false) => locale.text("configure-remote-assistant"),
                            (Work::Assistant, true) => locale.text("edit-assistant-connection"),
                            (Work::Transcription, false) => {
                                locale.text("configure-remote-transcription")
                            }
                            (Work::Transcription, true) => {
                                locale.text("edit-transcription-connection")
                            }
                        }
                        .into(),
                        move |reader, cx| reader.edit_remote_connection(work, cx),
                        cx,
                    ))
                    .when(current.enabled || current.endpoint().is_ok(), |row| {
                        row.child(crate::controls::switch(
                            ("toggle-remote", work as usize),
                            match work {
                                Work::Assistant => locale.text("use-remote-assistant"),
                                Work::Transcription => locale.text("offer-remote-transcription"),
                            },
                            current.enabled,
                            move |reader, _, cx| reader.toggle_remote(work, cx),
                            cx,
                        ))
                    }),
            );
        };
        let candidate = Endpoint::new(editor.address.read(cx).value(), "", None);
        let same_server = current
            .endpoint()
            .ok()
            .zip(candidate.as_ref().ok())
            .is_some_and(|(previous, candidate)| previous.base() == candidate.base());
        area = area
            .child(editor.address.clone())
            .child(editor.model.clone())
            .child(editor.key.clone())
            .when(
                candidate.is_ok_and(|endpoint| endpoint.is_plain_http()),
                |area| area.child(plain_http_notice(locale)),
            )
            .when(current.credential_id.is_some() && same_server, |area| {
                area.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .child(locale.text("api-key-saved-on-this-device"))
                        .child(button(
                            "remote-clear-key",
                            if editor.clear_key {
                                locale.text("keep-saved-key")
                            } else {
                                locale.text("remove-saved-key")
                            }
                            .into(),
                            |reader, cx| {
                                if let Some(editor) = &mut reader.remote_editor {
                                    editor.clear_key = !editor.clear_key;
                                    cx.notify();
                                }
                            },
                            cx,
                        )),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        "save-remote-connection",
                        locale.text("save-connection").into(),
                        Self::save_remote_connection,
                        cx,
                    ))
                    .child(button(
                        "cancel-remote-connection",
                        locale.text("cancel-connection-edit").into(),
                        |reader, cx| {
                            reader.remote_editor = None;
                            cx.notify();
                        },
                        cx,
                    )),
            )
            .when(!editor.message.is_empty(), |area| {
                area.child(
                    div()
                        .id("remote-connection-status")
                        .role(Role::Status)
                        .child(editor.message.clone()),
                )
            });
        area
    }

    fn edit_remote_connection(&mut self, work: Work, cx: &mut Context<Self>) {
        let current = self.remote_inference.route(work);
        let model_key = match work {
            Work::Assistant => "remote-assistant-model-placeholder",
            Work::Transcription => "remote-transcription-model-placeholder",
        };
        let address = cx.new(|cx| {
            TextEntry::localized_with_value(cx.focus_handle(), "server-address", &current.address)
        });
        let observe_address = cx.observe(&address, |_, _, cx| cx.notify());
        self.remote_editor = Some(Editor {
            work,
            address,
            _observe_address: observe_address,
            model: cx.new(|cx| {
                TextEntry::localized_with_value(cx.focus_handle(), model_key, &current.model)
            }),
            key: cx.new(|cx| TextEntry::password(cx.focus_handle(), "api-key-optional")),
            clear_key: false,
            message: String::new(),
        });
        cx.notify();
    }

    fn toggle_remote(&mut self, work: Work, cx: &mut Context<Self>) {
        let mut route = self.remote_inference.route(work).clone();
        if !route.enabled
            && let Err(message) = validate_route(&route.address, &route.model, language(cx))
        {
            self.status = message;
            cx.notify();
            return;
        }
        route.enabled = !route.enabled;
        self.status = self
            .commit_remote(work, route)
            .err()
            .map_or_else(String::new, |error| save_error(language(cx), &error));
        cx.notify();
    }

    fn save_remote_connection(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.remote_editor else {
            return;
        };
        let work = editor.work;
        let clear_key = editor.clear_key;
        let address = editor.address.read(cx).value().trim().to_owned();
        let model = editor.model.read(cx).value().trim().to_owned();
        let key = editor.key.read(cx).value().trim().to_owned();
        let previous = self.remote_inference.route(work).clone();
        let locale = language(cx);
        let saved = (|| {
            let endpoint = validate_route(&address, &model, locale)?;
            let same_server = previous
                .endpoint()
                .ok()
                .is_some_and(|before| before.base() == endpoint.base());
            let mut next = Route {
                enabled: previous.enabled && same_server,
                address,
                model,
                credential_id: None,
            };
            let mut new_key = None;
            if !key.is_empty() {
                Endpoint::new(&next.address, &next.model, Some(key.clone()))
                    .map_err(|_| locale.text("enter-an-api-key-without-spaces-or").to_owned())?;
                next.credential_id = Some(Uuid::new_v4());
                let name = next
                    .key_name(work)
                    .map_err(|error| vault_error(locale, &error))?
                    .expect("new credential ID");
                credential_store::save(&name, &key).map_err(|error| vault_error(locale, &error))?;
                new_key = Some(name);
            } else if same_server && !clear_key {
                next.credential_id = previous.credential_id;
            }
            let previous_removed = previous.credential_id != next.credential_id;
            if let Err(error) = self.commit_remote(work, next) {
                if let Some(name) = &new_key {
                    let _ = credential_store::remove(name);
                }
                return Err(save_error(locale, &error));
            }
            let cleanup = previous_removed.then(|| {
                let name = previous.key_name(work)?;
                name.as_deref().map_or(Ok(()), credential_store::remove)
            });
            Ok(cleanup
                .and_then(Result::err)
                .map(|error| vault_error(locale, &error)))
        })();
        match saved {
            Ok(cleanup_error) => {
                self.remote_editor = None;
                self.status = cleanup_error.unwrap_or_default();
            }
            Err(message) => {
                if let Some(editor) = &mut self.remote_editor {
                    editor.message = message;
                }
            }
        }
        cx.notify();
    }

    fn commit_remote(&mut self, work: Work, next: Route) -> io::Result<()> {
        let previous = self.remote_inference.route(work).clone();
        self.remote_inference.set(work, next);
        if let Err(error) = self.try_save_preferences() {
            self.remote_inference.set(work, previous);
            return Err(error);
        }
        if work == Work::Transcription {
            self.clear_remote_transcription_choice();
        }
        Ok(())
    }
}

fn save_error(locale: UiLanguage, error: &io::Error) -> String {
    locale.message(
        "could-not-save-your-app-settings",
        &[("error", (error).to_string())],
    )
}

pub(super) fn plain_http_notice(locale: UiLanguage) -> impl IntoElement {
    let notice = locale.text("this-http-connection-is-unencrypted-use-https");
    div()
        .id("remote-plain-http-notice")
        .role(Role::Status)
        .aria_label(notice)
        .text_sm()
        .child(notice)
}

pub(super) fn transport_error(error: &Error, locale: UiLanguage) -> String {
    match error {
        Error::InvalidEndpoint(reason) => {
            locale.message("remote-invalid-endpoint", &[("detail", reason.to_string())])
        }
        Error::InvalidInput(reason) => {
            locale.message("remote-invalid-input", &[("detail", reason.to_string())])
        }
        Error::Cancelled => locale.text("remote-request-cancelled").into(),
        Error::Deadline { origin } => {
            locale.message("remote-deadline", &[("origin", origin.to_owned())])
        }
        Error::Unreachable { origin } => {
            locale.message("remote-unreachable", &[("origin", origin.to_owned())])
        }
        Error::HttpStatus {
            origin,
            status,
            redirect,
            ..
        } => locale.message(
            if *redirect {
                "remote-http-redirect"
            } else {
                "remote-http-error"
            },
            &[
                ("origin", origin.to_owned()),
                ("status", status.to_string()),
            ],
        ),
        Error::Protocol(detail) => {
            locale.message("remote-invalid-response", &[("detail", detail.to_string())])
        }
        Error::ResponseTooLarge => locale.text("remote-response-too-large").into(),
        Error::ClientSetup | Error::WorkerStopped => locale.text("remote-connection-failed").into(),
    }
}

pub(super) fn assistant_notice(
    route: &Route,
    material: &'static str,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let locale = language(cx);
    let panel = div()
        .id("remote-assistant-notice")
        .role(Role::Status)
        .text_sm();
    match route.endpoint() {
        Ok(endpoint) => {
            let notice = locale.message(
                "remote-sends-material",
                &[
                    ("material", locale.text(material).to_owned()),
                    ("origin", endpoint.origin().to_owned()),
                ],
            );
            panel
                .aria_label(notice.clone())
                .child(notice)
                .when(endpoint.is_plain_http(), |panel| {
                    panel.child(plain_http_notice(locale))
                })
        }
        Err(_) => {
            let notice = locale.text("update-the-remote-assistant-connection-in-settings");
            panel.aria_label(notice).child(notice)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_ids_are_scoped_by_operation_endpoint_and_profile() {
        let one = Path::new("one/settings.json");
        let two = Path::new("two/settings.json");
        let id = Uuid::nil();
        let origin = "https://server.example";
        let assistant = credential_name(one, Work::Assistant, origin, id);
        assert_ne!(
            assistant,
            credential_name(one, Work::Transcription, origin, id)
        );
        assert_ne!(assistant, credential_name(two, Work::Assistant, origin, id));
        assert_ne!(
            assistant,
            credential_name(one, Work::Assistant, "https://other.example", id)
        );
        assert_ne!(
            assistant,
            credential_name(one, Work::Assistant, "https://server.example/other", id)
        );
        assert!(!assistant.contains("server"));
    }
}
