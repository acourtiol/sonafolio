use crate::{Reader, appearance::language, button};
use gpui::{AnyElement, Context, Role, div, prelude::*};
use serde::{Deserialize, Serialize};
use sonafolio_app_updates::OfficialRelease;

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Settings {
    #[serde(
        alias = "check_at_startup",
        alias = "checkAtStartup",
        deserialize_with = "deserialize_cadence"
    )]
    cadence: Cadence,
    last_official_check: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum Cadence {
    #[default]
    Manual,
    EveryStartup,
    Daily,
    Weekly,
    Monthly,
}

fn deserialize_cadence<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Cadence, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Legacy {
        Cadence(Cadence),
        Startup(bool),
    }
    Ok(match Legacy::deserialize(d)? {
        Legacy::Cadence(cadence) => cadence,
        Legacy::Startup(true) => Cadence::EveryStartup,
        Legacy::Startup(false) => Cadence::Manual,
    })
}

fn cadence_due(cadence: Cadence, last: Option<i64>, now: i64) -> bool {
    match cadence {
        Cadence::Manual | Cadence::EveryStartup => cadence == Cadence::EveryStartup,
        Cadence::Daily => last.is_none_or(|last| now.saturating_sub(last) >= 24 * 60 * 60),
        Cadence::Weekly => last.is_none_or(|last| now.saturating_sub(last) >= 7 * 24 * 60 * 60),
        Cadence::Monthly => last.is_none_or(|last| now.saturating_sub(last) >= 30 * 24 * 60 * 60),
    }
}

#[derive(Default)]
pub(super) struct AppUpdates {
    pub settings: Settings,
    installed: Option<String>,
    checking: bool,
    checked: bool,
    release: Option<OfficialRelease>,
    message: String,
}

impl AppUpdates {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            installed: sonafolio_app_updates::installed_version(),
            ..Default::default()
        }
    }

    fn version(&self) -> &str {
        self.installed
            .as_deref()
            .unwrap_or(env!("CARGO_PKG_VERSION"))
    }
}

impl Reader {
    pub(super) fn check_for_updates_at_startup(&mut self, cx: &mut Context<Self>) {
        self.start_runtime_updates(cx);
        if sonafolio_app_updates::official_release_supported()
            && cadence_due(
                self.app_updates.settings.cadence,
                self.app_updates.settings.last_official_check,
                chrono::Utc::now().timestamp(),
            )
        {
            self.check_official_release(cx);
        }
    }

    pub(super) fn render_app_updates(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !sonafolio_app_updates::official_release_supported() {
            return None;
        }
        let updates = &self.app_updates;
        let locale = language(cx);
        let heading = locale.text("app-updates");
        let version = locale.message(
            "current-version",
            &[("version", updates.version().to_owned())],
        );
        let mut section = div()
            .id("app-updates-settings")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("app-updates-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(heading)
                    .child(heading),
            )
            .child(
                div()
                    .id("current-app-version")
                    .role(Role::Label)
                    .aria_label(version.clone())
                    .text_sm()
                    .child(version),
            );

        let cadence = crate::controls::select(
            "official-release-check-cadence",
            locale.text("update-check-cadence"),
            Some(updates.settings.cadence),
            [
                (Cadence::Manual, locale.text("check-manually")),
                (Cadence::EveryStartup, locale.text("on-every-startup")),
                (Cadence::Daily, locale.text("daily")),
                (Cadence::Weekly, locale.text("weekly")),
                (Cadence::Monthly, locale.text("monthly")),
            ]
            .into_iter()
            .map(|(value, label)| (value, label.into(), true))
            .collect(),
            None,
            |reader, cadence, cx| {
                let old = reader.app_updates.settings.clone();
                reader.app_updates.settings.cadence = cadence;
                reader.persist_update_settings(old, cx);
                cx.notify();
            },
            cx,
        );
        let actions = crate::controls::action_row().child(cadence);
        let actions = if updates.checking {
            actions.child(
                div()
                    .id("official-release-checking")
                    .role(Role::Status)
                    .child(locale.text("checking-for-updates")),
            )
        } else {
            actions.child(button(
                "check-official-release",
                locale.text("check-for-updates").into(),
                Reader::check_official_release,
                cx,
            ))
        };
        section = section.child(crate::controls::field(
            locale.text("update-check-cadence"),
            actions,
        ));

        if updates.checked && updates.message.is_empty() {
            if let Some(release) = &updates.release {
                if sonafolio_app_updates::is_official_release_newer(release, updates.version()) {
                    let release_url = release.url.clone();
                    let found = locale.message(
                        "official-release-available",
                        &[("version", release.version.to_string())],
                    );
                    section = section.child(
                        crate::controls::action_row()
                            .child(div().text_sm().child(found))
                            .child(button(
                                "open-official-release",
                                locale.text("open-release-page").into(),
                                move |_, _| {
                                    let _ = open::that_detached(&release_url);
                                },
                                cx,
                            )),
                    );
                } else {
                    section =
                        section.child(div().text_sm().child(locale.text("app-is-up-to-date")));
                }
            } else {
                section = section.child(
                    div()
                        .text_sm()
                        .child(locale.text("no-compatible-release-found")),
                );
            }
        }
        if !updates.message.is_empty() {
            section = section.child(
                div()
                    .id("official-release-status")
                    .role(Role::Status)
                    .text_sm()
                    .child(updates.message.clone()),
            );
        }
        Some(section.into_any_element())
    }

    pub(super) fn check_official_release(&mut self, cx: &mut Context<Self>) {
        if self.app_updates.checking {
            return;
        }
        self.app_updates.checking = true;
        self.app_updates.message.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { sonafolio_app_updates::latest_official_release() })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.app_updates.checking = false;
                match result {
                    Ok(release) => {
                        reader.app_updates.release = release;
                        reader.app_updates.checked = true;
                        let old = reader.app_updates.settings.clone();
                        reader.app_updates.settings.last_official_check =
                            Some(chrono::Utc::now().timestamp());
                        if let Err(error) = reader.try_save_preferences() {
                            reader.app_updates.settings = old;
                            reader.note_io_error(crate::diagnostics::Operation::AppUpdate, &error);
                            reader.app_updates.message = language(cx).message(
                                "could-not-complete-the-update-task",
                                &[("error", error.to_string())],
                            );
                        }
                    }
                    Err(error) => {
                        reader.note_io_error(crate::diagnostics::Operation::AppUpdate, &error);
                        reader.app_updates.message = language(cx).message(
                            "could-not-complete-the-update-task",
                            &[("error", error.to_string())],
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn persist_update_settings(&mut self, old: Settings, cx: &mut Context<Self>) -> bool {
        if let Err(error) = self.try_save_preferences() {
            self.app_updates.settings = old;
            self.note_io_error(crate::diagnostics::Operation::AppUpdate, &error);
            self.app_updates.message = language(cx).message(
                "could-not-complete-the-update-task",
                &[("error", error.to_string())],
            );
            return false;
        }
        self.app_updates.message.clear();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{Cadence, cadence_due};

    #[test]
    fn cadence_respects_manual_startup_and_elapsed_intervals() {
        let now = 2_000_000;
        assert!(!cadence_due(Cadence::Manual, None, now));
        assert!(cadence_due(Cadence::EveryStartup, Some(now), now));
        assert!(cadence_due(Cadence::Daily, None, now));
        assert!(!cadence_due(Cadence::Daily, Some(now - 86_399), now));
        assert!(cadence_due(Cadence::Daily, Some(now - 86_400), now));
        assert!(!cadence_due(Cadence::Weekly, Some(now - 604_799), now));
        assert!(cadence_due(Cadence::Weekly, Some(now - 604_800), now));
        assert!(!cadence_due(Cadence::Monthly, Some(now - 2_591_999), now));
        assert!(cadence_due(Cadence::Monthly, Some(now - 2_592_000), now));
    }

    #[test]
    fn legacy_startup_setting_migrates_to_cadence() {
        let enabled: super::Settings = serde_json::from_str(r#"{"checkAtStartup":true}"#).unwrap();
        let disabled: super::Settings =
            serde_json::from_str(r#"{"checkAtStartup":false}"#).unwrap();
        assert_eq!(enabled.cadence, Cadence::EveryStartup);
        assert_eq!(disabled.cadence, Cadence::Manual);
    }
}
