use crate::{Reader, appearance::language, button, preferences::preference_file, recording};
use gpui::{AppContext, ClipboardItem, Context, Role, div, prelude::*};
use serde_json::json;
use sonafolio_mcp::{Client, Consent, audit};
use sonafolio_notebook::matters::{MatterIndexEntry, list};
use std::{io, path::PathBuf};

#[derive(Default)]
pub(super) struct McpSettings {
    client: Client,
    root: Option<PathBuf>,
    collections: Vec<MatterIndexEntry>,
    consent: Consent,
    generation: u64,
    loading: bool,
    confirm: bool,
    notice: Option<String>,
}

impl Reader {
    pub(super) fn load_mcp_settings(&mut self, cx: &mut Context<Self>) {
        let root = self
            .recording
            .library
            .clone()
            .or_else(|| recording::fallback_library(self.local_recordings_path()));
        let generation = self.mcp_settings.generation.wrapping_add(1);
        let client = self.mcp_settings.client;
        self.mcp_settings = McpSettings {
            client,
            root: root.clone(),
            generation,
            loading: root.is_some(),
            ..McpSettings::default()
        };
        let Some(root) = root else { return };
        cx.spawn(async move |reader, cx| {
            let (consent, collections) = cx
                .background_spawn(async move { (Consent::for_client(&root, client), list(&root)) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let settings = &mut reader.mcp_settings;
                if settings.generation != generation {
                    return;
                }
                settings.loading = false;
                settings.consent = consent;
                match collections {
                    Ok(index) => settings.collections = index.matters,
                    Err(error) => {
                        settings.notice = Some(language(cx).message(
                            "could-not-list-collections",
                            &[("error", (error).to_string())],
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_mcp_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = &self.mcp_settings;
        let locale = language(cx);
        let heading = locale.text("external-tools-mcp");
        let mut section = div()
            .id("mcp-settings")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("mcp-settings-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(heading)
                    .child(heading),
            )
            .child(
                div()
                    .text_sm()
                    .child(locale.text("choose-what-each-assistant-can-read-a")),
            );
        let mut clients = div().flex().flex_wrap().gap_2();
        for (index, client) in Client::ALL.into_iter().enumerate() {
            let label = match client {
                Client::Custom => locale.text("other-existing-client"),
                Client::Claude => "Claude Desktop",
                Client::Gemini => "Gemini CLI",
            };
            clients = clients.child(button(
                ("mcp-client", index),
                if client == settings.client {
                    format!("✓ {label}")
                } else {
                    label.to_owned()
                },
                move |reader, cx| {
                    if reader.mcp_settings.client != client {
                        reader.mcp_settings.client = client;
                        reader.load_mcp_settings(cx);
                    }
                },
                cx,
            ));
        }
        section = section.child(clients);
        if let Some(notice) = &settings.notice {
            section = section.child(mcp_notice(notice.clone()));
        }
        let Some(root) = &settings.root else {
            return section.child(
                div()
                    .text_sm()
                    .child(locale.text("choose-a-local-recording-folder-before-enabling")),
            );
        };
        let path = root.display().to_string();
        section = section.child(
            div()
                .id("mcp-library-path")
                .role(Role::Status)
                .aria_label(
                    locale.message("local-recording-folder", &[("path", (path).to_string())]),
                )
                .text_sm()
                .whitespace_nowrap()
                .text_ellipsis_start()
                .child(path),
        );
        if settings.loading {
            return section;
        }
        if settings.confirm {
            return section
                .child(
                    div()
                        .text_sm()
                        .child(locale.text("the-client-can-list-meetings-in-the")),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
                            "mcp-confirm",
                            locale.text("enable-access").into(),
                            |reader, cx| reader.change_mcp(|consent| consent.enabled = true, cx),
                            cx,
                        ))
                        .child(button(
                            "mcp-cancel",
                            locale.text("cancel").into(),
                            |reader, cx| {
                                reader.mcp_settings.confirm = false;
                                cx.notify();
                            },
                            cx,
                        )),
                );
        }
        if !settings.consent.enabled {
            return section.child(div().flex().child(button(
                "mcp-request-access",
                locale.text("enable-local-mcp-access").into(),
                |reader, cx| {
                    reader.mcp_settings.confirm = true;
                    cx.notify();
                },
                cx,
            )));
        }

        let mut choices = div().flex().flex_wrap().gap_2().child(button(
            "mcp-unassigned",
            if settings.consent.allow_unassigned {
                locale.text("include-recordings-outside-collections")
            } else {
                locale.text("mcp-settings-include-recordings-outside-collections")
            }
            .into(),
            |reader, cx| {
                reader.change_mcp(
                    |consent| consent.allow_unassigned = !consent.allow_unassigned,
                    cx,
                )
            },
            cx,
        ));
        for (index, collection) in settings.collections.iter().enumerate() {
            let id = collection.id.clone();
            let label = if settings.consent.allowed_matter_ids.contains(&id) {
                format!("✓ {}", collection.name)
            } else {
                collection.name.clone()
            };
            choices = choices.child(button(
                ("mcp-collection", index),
                label,
                move |reader, cx| {
                    reader.change_mcp(
                        |consent| {
                            if consent.allowed_matter_ids.contains(&id) {
                                consent.allowed_matter_ids.retain(|allowed| allowed != &id);
                            } else {
                                consent.allowed_matter_ids.push(id.clone());
                            }
                        },
                        cx,
                    );
                },
                cx,
            ));
        }
        for (i, label, enabled) in [
            (
                0,
                locale.text("transcript-search-and-speaker-names"),
                settings.consent.transcripts,
            ),
            (
                1,
                locale.text("generated-transcript-summaries"),
                settings.consent.generated_summaries,
            ),
        ] {
            choices = choices.child(button(
                ("mcp-content", i as usize),
                if enabled {
                    format!("✓ {label}")
                } else {
                    label.to_owned()
                },
                move |r, cx| {
                    r.change_mcp(
                        |policy| {
                            let field = if i == 0 {
                                &mut policy.transcripts
                            } else {
                                &mut policy.generated_summaries
                            };
                            *field = !*field;
                        },
                        cx,
                    )
                },
                cx,
            ));
        }
        choices = choices.child(button(
            "mcp-reviewed-minutes",
            if settings.consent.reviewed_minutes {
                locale.text("include-approved-minutes")
            } else {
                locale.text("mcp-settings-include-approved-minutes")
            }
            .into(),
            |reader, cx| reader.change_mcp(|c| c.reviewed_minutes = !c.reviewed_minutes, cx),
            cx,
        ));
        if settings.client == Client::Claude
            && let Some(package) = installed_claude_extension()
        {
            choices = choices.child(button(
                "mcp-claude-extension",
                locale.text("open-claude-desktop-extension").into(),
                move |_, cx| cx.open_with_system(&package),
                cx,
            ));
        }
        section
            .child(
                div()
                    .text_sm()
                    .child(locale.text("choose-the-collections-to-expose-a-recording")),
            )
            .child(choices)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        "mcp-copy",
                        locale.text("copy-client-configuration").into(),
                        Reader::copy_mcp_configuration,
                        cx,
                    ))
                    .child(button(
                        "mcp-audit",
                        locale.text("show-access-log-folder").into(),
                        Reader::show_mcp_audit,
                        cx,
                    ))
                    .child(button(
                        "mcp-disable",
                        locale.text("disable-mcp-access").into(),
                        |reader, cx| reader.change_mcp(|consent| consent.enabled = false, cx),
                        cx,
                    )),
            )
    }

    fn change_mcp(&mut self, change: impl FnOnce(&mut Consent), cx: &mut Context<Self>) {
        let settings = &mut self.mcp_settings;
        let Some(root) = settings.root.clone() else {
            return;
        };
        if settings.loading {
            return;
        }
        let generation = settings.generation;
        let client = settings.client;
        let mut consent = settings.consent.clone();
        change(&mut consent);
        settings.loading = true;
        settings.notice = None;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    consent.save_for(&root, client)?;
                    Ok::<_, io::Error>(consent)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let settings = &mut reader.mcp_settings;
                if generation != settings.generation {
                    return;
                }
                let locale = language(cx);
                settings.loading = false;
                match result {
                    Ok(consent) => {
                        settings.consent = consent;
                        settings.confirm = false;
                        settings.notice = Some(locale.text("access-settings-saved").into());
                    }
                    Err(error) => {
                        settings.notice = Some(locale.message(
                            "could-not-save-your-access-settings",
                            &[("error", (error).to_string())],
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_mcp_configuration(&mut self, cx: &mut Context<Self>) {
        let Some(root) = &self.mcp_settings.root else {
            return;
        };
        let locale = language(cx);
        let name = if cfg!(windows) {
            "sonafolio-mcp.exe"
        } else {
            "sonafolio-mcp"
        };
        let executable = std::env::current_exe()
            .ok()
            .map(|app| app.with_file_name(name));
        let Some(executable) = executable.filter(|path| path.is_file()) else {
            self.mcp_settings.notice = Some(
                locale
                    .text("the-sonafolio-mcp-executable-is-missing-from")
                    .into(),
            );
            cx.notify();
            return;
        };
        let mut args = vec![
            "--client".to_owned(),
            self.mcp_settings.client.id().to_owned(),
            "--storage-root".to_owned(),
            root.display().to_string(),
        ];
        if let Some((semantic, cache)) = self
            .local_setup
            .semantic_configuration()
            .zip(preference_file().and_then(|path| Some(path.parent()?.join("semantic-search"))))
        {
            args.extend([
                "--embedding-server".to_owned(),
                semantic.cpu_executable.display().to_string(),
                "--embedding-weights".to_owned(),
                semantic.weights.display().to_string(),
                "--embedding-model".to_owned(),
                semantic.model.component_id().to_owned(),
                "--cache-directory".to_owned(),
                cache.display().to_string(),
            ]);
        }
        let config = json!({"mcpServers":{"sonafolio":{
            "command":executable.to_string_lossy(),"args":args
        }}});
        if let Ok(config) = serde_json::to_string_pretty(&config) {
            cx.write_to_clipboard(ClipboardItem::new_string(config));
            self.mcp_settings.notice = Some(locale.text("client-configuration-copied").into());
            cx.notify();
        }
    }

    fn show_mcp_audit(&mut self, cx: &mut Context<Self>) {
        let Some(root) = &self.mcp_settings.root else {
            return;
        };
        let path = audit::directory(root);
        if path.is_dir() {
            cx.reveal_path(&path);
        } else {
            self.mcp_settings.notice = Some(
                language(cx)
                    .text("the-access-log-folder-will-appear-after")
                    .into(),
            );
            cx.notify();
        }
    }
}

fn mcp_notice(text: String) -> impl IntoElement {
    div()
        .id("mcp-notice")
        .role(Role::Status)
        .aria_label(text.clone())
        .text_sm()
        .child(text)
}

fn installed_claude_extension() -> Option<PathBuf> {
    let binary = std::env::current_exe().ok()?;
    let directory = binary.parent()?;
    let package = if cfg!(target_os = "macos") {
        directory.parent()?.join("Resources/sonafolio-claude.mcpb")
    } else {
        directory.join("sonafolio-claude.mcpb")
    };
    package.is_file().then_some(package)
}
