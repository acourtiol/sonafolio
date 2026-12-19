use crate::{Reader, appearance::language, button};
use gpui::{AnyElement, Context, Role, div, prelude::*};
use serde::{Deserialize, Serialize};
use sonafolio_app_updates::{Offer, OfficialRelease};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Settings {
    #[serde(
        alias = "check_at_startup",
        alias = "checkAtStartup",
        deserialize_with = "deserialize_cadence"
    )]
    cadence: Cadence,
    last_official_check: Option<i64>,
    // Older serialized schedules did not grant download permission.
    #[serde(default)]
    auto_download: bool,
    available_version: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            cadence: Cadence::Daily,
            last_official_check: None,
            auto_download: true,
            available_version: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum Cadence {
    Manual,
    EveryStartup,
    #[default]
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
    supported: bool,
    staged: Option<Offer>,
    transfer: Option<Arc<Transfer>>,
    retry_after: i64,
    checked: bool,
    release: Option<OfficialRelease>,
    message: String,
}

#[derive(Default)]
struct Transfer {
    cancel: AtomicBool,
    received: AtomicU64,
    total: AtomicU64,
}

impl Drop for AppUpdates {
    fn drop(&mut self) {
        if let Some(job) = &self.transfer {
            job.cancel.store(true, Ordering::Release);
        }
    }
}

impl AppUpdates {
    pub(super) fn staged(&self) -> bool {
        self.staged.is_some()
    }
    pub(super) fn new_version(&self) -> bool {
        self.release
            .as_ref()
            .is_some_and(|r| sonafolio_app_updates::is_official_release_newer(r, self.version()))
    }

    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            installed: sonafolio_app_updates::installed_version(),
            supported: sonafolio_app_updates::self_update_supported(),
            checking: false,
            checked: false,
            release: None,
            staged: None,
            transfer: None,
            retry_after: 0,
            message: String::new(),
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
        let settings = &self.app_updates.settings;
        let pending = settings.auto_download
            && settings
                .available_version
                .as_deref()
                .is_some_and(|version| version != self.app_updates.version());
        if sonafolio_app_updates::official_release_supported()
            && (pending
                || cadence_due(
                    self.app_updates.settings.cadence,
                    self.app_updates.settings.last_official_check,
                    chrono::Utc::now().timestamp(),
                ))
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
                    .text_size(gpui::px(16.))
                    .line_height(gpui::px(22.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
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
                if cadence == Cadence::Manual {
                    reader.app_updates.settings.auto_download = false;
                }
                reader.persist_update_settings(old, cx);
                cx.notify();
            },
            cx,
        );
        let actions = crate::controls::action_row().child(cadence);
        let actions = if updates.transfer.is_some() {
            actions
        } else if updates.checking {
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

        if updates.supported {
            section = section.child(crate::controls::switch(
                "auto-download-app",
                locale.text("download-updates-automatically"),
                updates.settings.auto_download,
                |r, on, c| {
                    let old = r.app_updates.settings.clone();
                    r.app_updates.settings.auto_download = on;
                    if on && r.app_updates.settings.cadence == Cadence::Manual {
                        r.app_updates.settings.cadence = Cadence::Daily;
                    }
                    if r.persist_update_settings(old, c) && on {
                        r.app_update_tick(c);
                    }
                    c.notify();
                },
                cx,
            ));
        }
        if updates.checked {
            if let Some(release) = &updates.release {
                if sonafolio_app_updates::is_official_release_newer(release, updates.version()) {
                    let release_url = release.url.clone();
                    let found = locale.message(
                        "official-release-available",
                        &[("version", release.version.to_string())],
                    );
                    let mut row = crate::controls::action_row().child(div().text_sm().child(found));
                    if let Some(transfer) = &updates.transfer {
                        let total = transfer.total.load(Ordering::Acquire);
                        let percent = transfer
                            .received
                            .load(Ordering::Relaxed)
                            .saturating_mul(100)
                            .checked_div(total)
                            .unwrap_or(0);
                        row =
                            row.child(div().text_sm().child(locale.message(
                                "downloading-update",
                                &[("percent", percent.to_string())],
                            )));
                    } else if updates.supported && !updates.checking {
                        row = if updates.staged() {
                            row.child(button(
                                "restart-update",
                                locale
                                    .text(
                                        if updates
                                            .staged
                                            .as_ref()
                                            .is_some_and(Offer::uses_native_installer)
                                        {
                                            if cfg!(windows) {
                                                "open-windows-installer"
                                            } else {
                                                "replace-appimage"
                                            }
                                        } else {
                                            "restart-and-apply"
                                        },
                                    )
                                    .into(),
                                Reader::apply_app_update,
                                cx,
                            ))
                        } else {
                            row.child(button(
                                "get-update",
                                locale.text("download-update").into(),
                                Reader::download_app_update,
                                cx,
                            ))
                        };
                    }
                    section = section.child(row.child(button(
                        "open-official-release",
                        locale.text("open-release-page").into(),
                        move |_, _| {
                            let _ = open::that_detached(&release_url);
                        },
                        cx,
                    )));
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
        if self.app_updates.checking || self.app_updates.transfer.is_some() {
            return;
        }
        self.app_updates.checking = true;
        self.app_updates.retry_after = chrono::Utc::now().timestamp() + 3600;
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
                        if release != reader.app_updates.release {
                            reader.app_updates.staged = None;
                        }
                        reader.app_updates.release = release;
                        reader.app_updates.retry_after = 0;
                        reader.app_updates.checked = true;
                        let old = reader.app_updates.settings.clone();
                        reader.app_updates.settings.available_version = reader
                            .app_updates
                            .release
                            .as_ref()
                            .filter(|_| reader.app_updates.new_version())
                            .map(|r| r.version.to_string());
                        reader.app_updates.settings.last_official_check =
                            Some(chrono::Utc::now().timestamp());
                        if let Err(error) = reader.try_save_preferences() {
                            reader.app_updates.settings = old;
                            reader.app_updates.retry_after = chrono::Utc::now().timestamp() + 3600;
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

    pub(super) fn app_update_tick(&mut self, cx: &mut Context<Self>) {
        let u = &self.app_updates;
        if let Some(job) = &u.transfer {
            if self.recording.busy_with_audio() {
                job.cancel.store(true, Ordering::Release);
            }
            return;
        }
        let now = chrono::Utc::now().timestamp();
        if !sonafolio_app_updates::official_release_supported()
            || u.checking
            || now < u.retry_after
            || !self.app_update_idle()
        {
            return;
        }
        if !matches!(u.settings.cadence, Cadence::EveryStartup | Cadence::Manual)
            && cadence_due(u.settings.cadence, u.settings.last_official_check, now)
        {
            self.check_official_release(cx);
        } else if u.supported && u.settings.auto_download && u.new_version() && !u.staged() {
            self.download_app_update(cx);
        }
    }

    fn download_app_update(&mut self, cx: &mut Context<Self>) {
        let Some(release) = self.app_updates.release.clone() else {
            return;
        };
        if self.app_updates.checking
            || self.app_updates.transfer.is_some()
            || !self.app_updates.supported
        {
            return;
        }
        if self.recording.busy_with_audio() {
            self.app_updates.message = language(cx)
                .text("finish-or-cancel-recording-processing-and-editing")
                .into();
            cx.notify();
            return;
        }
        let current = self.app_updates.version().to_owned();
        let task = Arc::new(Transfer::default());
        self.app_updates.transfer = Some(task.clone());
        self.app_updates.message.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let check =
                        sonafolio_app_updates::official_offer(&release, &current, &task.cancel)?;
                    let offer = check
                        .offer
                        .ok_or_else(|| std::io::Error::other("Missing update package"))?;
                    task.total.store(offer.bytes(), Ordering::Release);
                    if !check.staged {
                        sonafolio_app_updates::download(&offer, &task.cancel, &task.received)?;
                    }
                    Ok::<_, std::io::Error>(offer)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.app_updates.transfer = None;
                match result {
                    Ok(offer) => reader.app_updates.staged = Some(offer),
                    Err(error) => {
                        reader.app_updates.retry_after = chrono::Utc::now().timestamp() + 3600;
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
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
                if !reader
                    .update(cx, |r, c| {
                        let Some(job) = &r.app_updates.transfer else {
                            return false;
                        };
                        if r.recording.busy_with_audio() {
                            job.cancel.store(true, Ordering::Release);
                        }
                        c.notify();
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply_app_update(&mut self, cx: &mut Context<Self>) {
        let Some(offer) = self.app_updates.staged.clone() else {
            return;
        };
        if !self.app_update_idle()
            || self.microphone_test_running()
            || self.collection_export_running()
            || self.agenda.update_busy()
            || self.global_vocabulary_editor.is_some()
            || !self.request_application_quit(cx)
        {
            self.app_updates.message = language(cx)
                .text("finish-or-cancel-recording-processing-and-editing")
                .into();
        } else {
            // Keep the final local digest check and quit together so recording
            // cannot begin between the idle check and the updater handoff.
            match sonafolio_app_updates::apply(&offer, &AtomicBool::new(false)) {
                Ok(()) => cx.quit(),
                Err(error) => {
                    self.app_updates.staged = None;
                    self.app_updates.message = language(cx).message(
                        "could-not-complete-the-update-task",
                        &[("error", error.to_string())],
                    );
                }
            }
        }
        cx.notify();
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
        if old.auto_download
            && !self.app_updates.settings.auto_download
            && let Some(job) = &self.app_updates.transfer
        {
            job.cancel.store(true, Ordering::Release);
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
    fn fresh_install_checks_daily_and_downloads_while_idle() {
        let fresh = super::Settings::default();
        assert_eq!(fresh.cadence, Cadence::Daily);
        assert!(fresh.auto_download);
        let manual: super::Settings =
            serde_json::from_str(r#"{"cadence":"manual","autoDownload":false}"#).unwrap();
        assert_eq!(manual.cadence, Cadence::Manual);
        assert!(!manual.auto_download);
    }

    #[test]
    fn legacy_startup_setting_migrates_to_cadence() {
        let enabled: super::Settings = serde_json::from_str(r#"{"checkAtStartup":true}"#).unwrap();
        let disabled: super::Settings =
            serde_json::from_str(r#"{"checkAtStartup":false}"#).unwrap();
        assert!(!enabled.auto_download && !disabled.auto_download);
        assert_eq!(enabled.cadence, Cadence::EveryStartup);
        assert_eq!(disabled.cadence, Cadence::Manual);
    }
}
