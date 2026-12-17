use crate::{
    Reader,
    appearance::{colors, language},
    button,
    controls::action_row,
    preferences::preference_file,
    recording,
    workspace::{self, glyph, icon},
};
use gpui::{ClipboardItem, Context, Role, div, prelude::*};
use serde_json::json;
use sonafolio_mcp::{Client, Consent, audit};
use sonafolio_notebook::matters::{MatterIndexEntry, list};
use std::{io, path::PathBuf};

#[derive(Default)]
pub(super) struct McpSettings {
    legacy_access: bool,
    root: Option<PathBuf>,
    collections: Vec<MatterIndexEntry>,
    consent: Consent,
    generation: u64,
    loading: bool,
    guide: bool,
    saving: bool,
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
        self.mcp_settings = McpSettings {
            root: root.clone(),
            generation,
            loading: root.is_some(),
            ..McpSettings::default()
        };
        let Some(root) = root else { return };
        cx.spawn(async move |reader, cx| {
            let (consent, legacy_access, collections) = cx
                .background_spawn(async move {
                    (
                        Consent::load(&root),
                        legacy_grants(&root).next().is_some(),
                        list(&root),
                    )
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let settings = &mut reader.mcp_settings;
                if settings.generation != generation {
                    return;
                }
                settings.loading = false;
                settings.consent = consent;
                settings.legacy_access = legacy_access;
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
        let p = colors(cx);
        let installed = crate::runtime_updates::active_path("mcp").is_some();
        let enabled = settings.consent.enabled;
        let guide_label = locale.text("mcp-setup-guide");
        let mut section = div()
            .id("mcp-settings")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                action_row()
                    .child(
                        div()
                            .id("mcp-settings-heading")
                            .role(Role::Heading)
                            .aria_level(3)
                            .aria_label(heading)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(heading),
                    )
                    .child(
                        workspace::action(
                            "mcp-guide",
                            guide_label.into(),
                            |r, c| {
                                r.mcp_settings.guide = !r.mcp_settings.guide;
                                c.notify();
                            },
                            cx,
                        )
                        .aria_expanded(settings.guide)
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_sm()
                        .text_color(p.accent)
                        .rounded_md()
                        .px_1()
                        .py_1()
                        .hover(|s| s.bg(p.selected))
                        .focus_visible(|s| s.bg(p.selected))
                        .child(
                            div()
                                .size(gpui::px(19.))
                                .border_1()
                                .border_color(p.accent)
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .child("?"),
                        )
                        .child(guide_label),
                    )
                    .child(div().flex_1())
                    .when(settings.root.is_some() && !settings.loading, |row| {
                        row.child(crate::controls::switch(
                            "mcp-enabled",
                            locale.text(if enabled {
                                "mcp-enabled"
                            } else if installed {
                                "mcp-enable"
                            } else {
                                "mcp-install-enable"
                            }),
                            enabled,
                            |r, on, c| r.change_mcp(|policy| policy.enabled = on, c),
                            cx,
                        ))
                    }),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child(locale.text("choose-what-each-assistant-can-read-a")),
            )
            .when(settings.guide, |s| s.child(self.mcp_guide(cx)));
        if settings.legacy_access {
            section = section
                .child(div().text_sm().child(locale.text("mcp-legacy-warning")))
                .child(button(
                    "revoke-legacy-mcp",
                    locale.text("mcp-revoke-legacy").into(),
                    |r, c| r.update_mcp(None, c),
                    cx,
                ));
        }
        if let Some(notice) = &settings.notice
            && (!installed || notice != locale.text("mcp-install-requested"))
        {
            section = section.child(mcp_notice(notice.clone()));
        }
        if settings.root.is_none() {
            return section.child(
                div()
                    .text_sm()
                    .child(locale.text("choose-a-local-recording-folder-before-enabling")),
            );
        }
        if settings.loading || !enabled {
            return section;
        }
        section = section.child(
            action_row()
                .when(!installed, |row| {
                    row.when(!self.runtime_updates.component_pending("mcp"), |row| {
                        row.child(button(
                            "mcp-install",
                            locale.text("install-mcp").into(),
                            |r, c| r.request_runtime_component("mcp", c),
                            cx,
                        ))
                    })
                    .child(button(
                        "mcp-downloads",
                        locale.text("downloads").into(),
                        Reader::open_downloads,
                        cx,
                    ))
                })
                .when(!settings.guide, |row| {
                    row.child(workspace::primary(
                        "mcp-copy",
                        locale.text("copy-client-configuration").into(),
                        |r, c| r.copy_mcp_configuration(CopyPart::Json, c),
                        cx,
                    ))
                })
                .child(button(
                    "mcp-audit",
                    locale.text("show-access-log-folder").into(),
                    Reader::show_mcp_audit,
                    cx,
                )),
        );
        if !settings.consent.allow_unassigned && settings.consent.allowed_matter_ids.is_empty() {
            section = section.child(
                div()
                    .text_sm()
                    .text_color(p.warning)
                    .child(locale.text("mcp-no-selection")),
            );
        }
        let mut choices = div()
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(locale.text("collections")),
            )
            .child(crate::controls::checkbox(
                "mcp-unassigned",
                locale.text("mcp-settings-include-recordings-outside-collections"),
                settings.consent.allow_unassigned,
                |reader, cx| reader.change_mcp(|c| c.allow_unassigned = !c.allow_unassigned, cx),
                cx,
            ));
        for (index, collection) in settings.collections.iter().enumerate() {
            let id = collection.id.clone();
            choices = choices.child(crate::controls::checkbox(
                ("mcp-collection", index),
                collection.name.clone(),
                settings.consent.allowed_matter_ids.contains(&id),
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
        choices = choices.child(
            div()
                .mt_2()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(locale.text("mcp-content")),
        );
        for (index, (label, enabled)) in [
            (
                "transcript-search-and-speaker-names",
                settings.consent.transcripts,
            ),
            (
                "generated-transcript-summaries",
                settings.consent.generated_summaries,
            ),
            (
                "mcp-settings-include-approved-minutes",
                settings.consent.reviewed_minutes,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            choices = choices.child(crate::controls::checkbox(
                ("mcp-content", index),
                locale.text(label),
                enabled,
                move |r, cx| {
                    r.change_mcp(
                        |c| match index {
                            0 => c.transcripts = !c.transcripts,
                            1 => c.generated_summaries = !c.generated_summaries,
                            _ => c.reviewed_minutes = !c.reviewed_minutes,
                        },
                        cx,
                    )
                },
                cx,
            ));
        }
        section
            .child(choices)
            .when(!settings.collections.is_empty(), |s| {
                s.child(
                    div()
                        .text_xs()
                        .text_color(p.muted)
                        .child(locale.text("choose-the-collections-to-expose-a-recording")),
                )
            })
    }

    fn mcp_guide(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let l = language(cx);
        let p = colors(cx);
        let mut guide = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_lg()
            .bg(p.background)
            .border_1()
            .border_color(p.border);
        for (index, (symbol, title, detail)) in [
            (
                icon!("lock").as_slice(),
                "mcp-step-enable",
                "mcp-step-enable-detail",
            ),
            (
                icon!("settings").as_slice(),
                "mcp-step-copy",
                "mcp-step-copy-detail",
            ),
            (
                icon!("check").as_slice(),
                "mcp-step-test",
                "mcp-step-test-detail",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            guide = guide.child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .size(gpui::px(36.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(p.selected)
                            .rounded_full()
                            .child(glyph(symbol, 18., p.accent)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(format!("{}. {}", index + 1, l.text(title))),
                            )
                            .child(div().text_sm().text_color(p.muted).child(l.text(detail)))
                            .when(index == 1 && self.mcp_settings.root.is_some(), |step| {
                                let actions = [
                                    ("mcp-copy-json", CopyPart::Json),
                                    ("mcp-copy-command", CopyPart::Command),
                                    ("mcp-copy-args", CopyPart::Arguments),
                                ]
                                .map(|(key, part)| (key, l.text(key), part));
                                let width = actions
                                    .iter()
                                    .map(|(_, label, _)| workspace::action_width(label, false))
                                    .fold(gpui::px(0.), |a, b| a.max(b));
                                let mut row = action_row();
                                for (key, label, part) in actions {
                                    row = row.child(
                                        button(
                                            key,
                                            label.into(),
                                            move |r, c| r.copy_mcp_configuration(part, c),
                                            cx,
                                        )
                                        .w(width),
                                    );
                                }
                                step.child(row)
                            }),
                    ),
            );
        }
        guide
    }

    fn change_mcp(&mut self, change: impl FnOnce(&mut Consent), cx: &mut Context<Self>) {
        let mut consent = self.mcp_settings.consent.clone();
        change(&mut consent);
        self.update_mcp(Some(consent), cx);
    }

    // None revokes older launch configurations without changing the shared server.
    fn update_mcp(&mut self, policy: Option<Consent>, cx: &mut Context<Self>) {
        let settings = &mut self.mcp_settings;
        let Some(root) = settings.root.clone() else {
            return;
        };
        if settings.loading || settings.saving {
            return;
        }
        let generation = settings.generation;
        let enabling = !settings.consent.enabled && policy.as_ref().is_some_and(|p| p.enabled);
        settings.saving = true;
        settings.notice = None;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    if enabling {
                        std::fs::create_dir_all(&root)?;
                    }
                    save_access(&root, policy.as_ref())?;
                    Ok::<_, io::Error>((
                        Consent::load(&root),
                        legacy_grants(&root).next().is_some(),
                    ))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let settings = &mut reader.mcp_settings;
                if generation != settings.generation {
                    return;
                }
                let locale = language(cx);
                settings.saving = false;
                match result {
                    Ok((consent, legacy_access)) => {
                        settings.legacy_access = legacy_access;
                        settings.consent = consent;
                        if enabling
                            && settings.consent.enabled
                            && crate::runtime_updates::active_path("mcp").is_none()
                        {
                            settings.notice = Some(locale.text("mcp-install-requested").into());
                            reader.request_runtime_component("mcp", cx);
                        } else {
                            settings.notice = Some(locale.text("access-settings-saved").into());
                        }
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

    fn copy_mcp_configuration(&mut self, part: CopyPart, cx: &mut Context<Self>) {
        let Some(root) = &self.mcp_settings.root else {
            return;
        };
        let locale = language(cx);
        // The desktop launcher path is stable while the server is downloading.
        let executable = std::env::current_exe().ok();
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
            "--mcp".to_owned(),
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
        let text = part.text(&executable.to_string_lossy(), &args);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.mcp_settings.notice = Some(
            locale
                .text(match part {
                    CopyPart::Json => "client-configuration-copied",
                    CopyPart::Command => "mcp-command-copied",
                    CopyPart::Arguments => "mcp-args-copied",
                })
                .into(),
        );
        cx.notify();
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

#[derive(Clone, Copy)]
enum CopyPart {
    Json,
    Command,
    Arguments,
}

impl CopyPart {
    fn text(&self, command: &str, args: &[String]) -> String {
        match self {
            Self::Command => command.to_owned(),
            Self::Arguments => json!(args).to_string(),
            Self::Json => format!(
                "{:#}",
                json!({"mcpServers":{"sonafolio":{"command":command,"args":args}}})
            ),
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

fn legacy_grants(root: &std::path::Path) -> impl Iterator<Item = (Client, Consent)> + '_ {
    Client::ALL
        .into_iter()
        .filter(|client| *client != Client::Custom)
        .filter_map(move |client| {
            let consent = Consent::for_client(root, client);
            consent.enabled.then_some((client, consent))
        })
}

fn save_access(root: &std::path::Path, policy: Option<&Consent>) -> io::Result<()> {
    if let Some(policy) = policy {
        policy.save(root)?;
        if policy.enabled {
            return Ok(());
        }
    }
    for (client, mut consent) in legacy_grants(root) {
        consent.enabled = false;
        consent.save_for(root, client)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clipboard_formats_preserve_paths_and_agree() {
        let command = "/Applications/Sonafolio QA.app/Contents/MacOS/sonafolio";
        let args = vec![
            "--mcp".to_owned(),
            "--storage-root".into(),
            r#"C:\My recordings\Équipe"#.into(),
        ];
        let full: serde_json::Value =
            serde_json::from_str(&CopyPart::Json.text(command, &args)).unwrap();
        let server = &full["mcpServers"]["sonafolio"];
        assert_eq!(server["command"], CopyPart::Command.text(command, &args));
        let separate: Vec<String> =
            serde_json::from_str(&CopyPart::Arguments.text(command, &args)).unwrap();
        assert_eq!(separate, args);
        assert_eq!(server["args"], json!(separate));
    }

    #[test]
    fn legacy_access_is_never_merged_and_can_be_revoked() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let old = Consent {
            enabled: true,
            allow_unassigned: true,
            ..Default::default()
        };
        old.save_for(root, Client::Second).unwrap();
        let shared = Consent {
            enabled: true,
            ..Default::default()
        };
        save_access(root, Some(&shared)).unwrap();
        assert_eq!(Consent::load(root), shared);
        assert_eq!(legacy_grants(root).count(), 1);
        save_access(root, None).unwrap();
        assert_eq!(Consent::load(root), shared);
        assert!(!Consent::for_client(root, Client::Second).enabled);
        old.save_for(root, Client::Claude).unwrap();
        save_access(root, Some(&Consent::default())).unwrap();
        assert!(!Consent::load(root).enabled);
        assert_eq!(legacy_grants(root).count(), 0);
    }
}
