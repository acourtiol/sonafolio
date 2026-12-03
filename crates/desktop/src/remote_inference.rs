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
use localscribe_assistant::{SummaryError, SummaryRuntime};
use localscribe_inference::{Endpoint, Error};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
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
            Self::Assistant => locale.pick("Remote assistant", "Assistant à distance"),
            Self::Transcription => locale.pick(
                "Remote re-transcription",
                "Nouvelle transcription à distance",
            ),
        }
    }

    fn explanation(self, locale: UiLanguage) -> &'static str {
        match self {
            Self::Assistant => locale.pick(
                "Send transcript excerpts, questions and recap material to an OpenAI-compatible server you choose.",
                "Envoyez des extraits de transcription, vos questions et les éléments du compte rendu à un serveur compatible OpenAI de votre choix.",
            ),
            Self::Transcription => locale.pick(
                "Offer a server for individual re-transcription jobs. Recording and import use this computer.",
                "Proposez un serveur pour relancer une transcription au cas par cas. L’enregistrement et l’import restent sur cet ordinateur.",
            ),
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
    pub fn endpoint(&self) -> Result<Endpoint, localscribe_inference::Error> {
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
            return Err(locale
                .pick(
                    "Enter the name of the server’s transcription model.",
                    "Saisissez le nom du modèle de transcription du serveur.",
                )
                .into());
        }
        validate_route(&self.address, model, locale)?;
        let key = self
            .key_name(work)
            .map_err(|error| vault_error(locale, &error))?
            .map(|name| {
                credential_store::load(&name)
                    .map_err(|error| vault_error(locale, &error))?
                    .ok_or_else(|| {
                        locale.pick(
                            "The API key is missing from this device. Replace it or remove it in Settings.",
                            "La clé API est introuvable sur cet appareil. Remplacez-la ou supprimez-la dans les paramètres.",
                        ).to_owned()
                    })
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
    format!("{:x}", hash.finalize())
}

fn validate_route(address: &str, model: &str, locale: UiLanguage) -> Result<Endpoint, String> {
    Endpoint::new(address, model, None).map_err(|_| {
        locale.pick(
            "Enter a full HTTPS or HTTP server address without credentials, a query, or a fragment. Check the model name for invalid characters.",
            "Saisissez une adresse HTTPS ou HTTP complète sans identifiants, paramètres ni fragment. Vérifiez le nom du modèle.",
        ).into()
    })
}

fn vault_error(locale: UiLanguage, error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::Unsupported {
        locale.pick(
            "This platform has no supported operating-system vault for an API key.",
            "Aucun gestionnaire de mots de passe pris en charge ne peut enregistrer la clé API sur cette plateforme.",
        ).into()
    } else {
        locale.pick(
            format!("The operating-system credential vault reported an error. {error}"),
            format!("Le gestionnaire de mots de passe du système a signalé une erreur. {error}"),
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
            return Err(locale.pick(
                "Wait for the local model test to finish.",
                "Attendez la fin du test du modèle local.",
            ));
        }
        let route = &self.remote_inference.assistant;
        if route.enabled {
            Ok(AssistantTarget::Remote(route.clone()))
        } else {
            self.local_setup
                .assistant(task)
                .map(AssistantTarget::Local)
                .ok_or_else(|| {
                    locale.pick(
                        "Set up the local assistant first.",
                        "Configurez d’abord l’assistant local.",
                    )
                })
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
                |_| {
                    locale
                        .pick("Server address needed", "Adresse du serveur requise")
                        .into()
                },
                |endpoint| endpoint.origin().to_owned(),
            )
        } else {
            locale.pick("This computer", "Sur cet ordinateur").into()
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
                            (Work::Assistant, false) => locale.pick(
                                "Configure remote assistant",
                                "Configurer l’assistant à distance",
                            ),
                            (Work::Assistant, true) => locale.pick(
                                "Edit assistant connection",
                                "Modifier la connexion de l’assistant",
                            ),
                            (Work::Transcription, false) => locale.pick(
                                "Configure remote transcription",
                                "Configurer la transcription à distance",
                            ),
                            (Work::Transcription, true) => locale.pick(
                                "Edit transcription connection",
                                "Modifier la connexion de transcription",
                            ),
                        }
                        .into(),
                        move |reader, cx| reader.edit_remote_connection(work, cx),
                        cx,
                    ))
                    .when(current.enabled || current.endpoint().is_ok(), |row| {
                        row.child(button(
                            ("toggle-remote", work as usize),
                            match (work, current.enabled) {
                                (Work::Assistant, false) => locale.pick(
                                    "Use remote assistant",
                                    "Utiliser l’assistant à distance",
                                ),
                                (Work::Assistant, true) => {
                                    locale.pick("Use local assistant", "Utiliser l’assistant local")
                                }
                                (Work::Transcription, false) => locale.pick(
                                    "Offer remote transcription",
                                    "Proposer la transcription à distance",
                                ),
                                (Work::Transcription, true) => locale.pick(
                                    "Offer local transcription only",
                                    "Proposer uniquement la transcription locale",
                                ),
                            }
                            .into(),
                            move |reader, cx| reader.toggle_remote(work, cx),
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
                        .child(locale.pick(
                            "API key saved on this device",
                            "Clé API enregistrée sur cet appareil",
                        ))
                        .child(button(
                            "remote-clear-key",
                            if editor.clear_key {
                                locale.pick("Keep saved key", "Conserver la clé enregistrée")
                            } else {
                                locale.pick("Remove saved key", "Supprimer la clé enregistrée")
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
                        locale
                            .pick("Save connection", "Enregistrer la connexion")
                            .into(),
                        Self::save_remote_connection,
                        cx,
                    ))
                    .child(button(
                        "cancel-remote-connection",
                        locale
                            .pick(
                                "Cancel connection edit",
                                "Annuler la modification de la connexion",
                            )
                            .into(),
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
        let (english_model, french_model) = match work {
            Work::Assistant => ("Model name (optional)", "Nom du modèle (facultatif)"),
            Work::Transcription => (
                "Default transcription model (optional)",
                "Modèle de transcription par défaut (facultatif)",
            ),
        };
        let address = cx.new(|cx| {
            TextEntry::localized_with_value(
                cx.focus_handle(),
                "Server address",
                "Adresse du serveur",
                &current.address,
            )
        });
        let observe_address = cx.observe(&address, |_, _, cx| cx.notify());
        self.remote_editor = Some(Editor {
            work,
            address,
            _observe_address: observe_address,
            model: cx.new(|cx| {
                TextEntry::localized_with_value(
                    cx.focus_handle(),
                    english_model,
                    french_model,
                    &current.model,
                )
            }),
            key: cx.new(|cx| {
                TextEntry::password(
                    cx.focus_handle(),
                    "API key (optional)",
                    "Clé API (facultative)",
                )
            }),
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
                Endpoint::new(&next.address, &next.model, Some(key.clone())).map_err(|_| {
                    locale
                        .pick(
                            "Enter an API key without spaces or control characters.",
                            "Saisissez une clé API sans espace ni caractère de contrôle.",
                        )
                        .to_owned()
                })?;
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
    locale.pick(
        format!("Could not save your app settings. {error}"),
        format!("Impossible d’enregistrer les paramètres de l’application. {error}"),
    )
}

pub(super) fn plain_http_notice(locale: UiLanguage) -> impl IntoElement {
    let notice = locale.pick(
        "This HTTP connection is unencrypted. Use HTTPS unless you trust the network.",
        "Cette connexion HTTP est en clair. Utilisez HTTPS sauf sur un réseau de confiance.",
    );
    div()
        .id("remote-plain-http-notice")
        .role(Role::Status)
        .aria_label(notice)
        .text_sm()
        .child(notice)
}

pub(super) fn transport_error(error: &Error, locale: UiLanguage) -> String {
    if locale == UiLanguage::English {
        return error.to_string();
    }
    match error {
        Error::InvalidEndpoint(_) => "Vérifiez l’adresse du serveur dans les paramètres.".into(),
        Error::InvalidInput(_) => "Vérifiez le modèle et la clé API de la connexion.".into(),
        Error::Cancelled => "La requête a été annulée.".into(),
        Error::Deadline { origin } => format!("Le délai de réponse de {origin} a été dépassé."),
        Error::Unreachable { origin } => format!("Impossible de joindre {origin}."),
        Error::HttpStatus {
            origin,
            status,
            redirect: true,
            ..
        } => format!(
            "{origin} a répondu avec le code HTTP {status}. Entrez l’adresse finale dans les paramètres."
        ),
        Error::HttpStatus { origin, status, .. } => {
            format!("{origin} a répondu avec le code HTTP {status}.")
        }
        Error::Protocol(_) => {
            "La réponse du serveur était incomplète ou dans un format inattendu.".into()
        }
        Error::ResponseTooLarge => "La réponse du serveur dépasse la taille maximale.".into(),
        Error::ClientSetup | Error::WorkerStopped => {
            "La connexion au serveur n’a pas pu être établie.".into()
        }
    }
}

pub(super) fn assistant_notice(
    route: &Route,
    material: (&str, &str),
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let locale = language(cx);
    let panel = div()
        .id("remote-assistant-notice")
        .role(Role::Status)
        .text_sm();
    match route.endpoint() {
        Ok(endpoint) => {
            let notice = locale.pick(
                format!("This sends {} to {}.", material.0, endpoint.origin()),
                format!(
                    "Cette action envoie {} à {}.",
                    material.1,
                    endpoint.origin()
                ),
            );
            panel
                .aria_label(notice.clone())
                .child(notice)
                .when(endpoint.is_plain_http(), |panel| {
                    panel.child(plain_http_notice(locale))
                })
        }
        Err(_) => {
            let notice = locale.pick(
                "Update the remote assistant connection in Settings.",
                "Corrigez la connexion de l’assistant à distance dans les paramètres.",
            );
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
