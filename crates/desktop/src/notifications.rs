use crate::{Reader, appearance::language, button, colors};
use gpui::{AnyElement, Context, Pixels, Role, div, prelude::*, px};
use std::{collections::VecDeque, time::Duration};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Download {
    Local,
    Publisher,
    SpeechModel,
    SpeechEngine,
    SlideLanguages,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Ready,
    Current,
    Cancelled,
    Failed,
}

impl Outcome {
    pub(super) fn label(self, locale: crate::appearance::Language) -> &'static str {
        locale.text(match self {
            Self::Ready => "download-notification-finished",
            Self::Current => "this-model-is-current",
            Self::Cancelled => "download-cancelled",
            Self::Failed => "download-notification-failed",
        })
    }
}

pub(super) struct DownloadResult {
    pub(super) item: String,
    pub(super) outcome: Outcome,
    pub(super) detail: Option<String>,
}

struct Toast {
    id: usize,
    download: Download,
    result: Option<(String, Outcome)>,
}

#[derive(Default)]
pub(super) struct Notifications {
    next_id: usize,
    toasts: Vec<Toast>,
    recent: VecDeque<DownloadResult>,
}

impl Notifications {
    pub(super) fn recent(&self) -> impl Iterator<Item = &DownloadResult> {
        self.recent.iter()
    }

    fn dismiss(&mut self, id: usize) {
        self.toasts.retain(|toast| toast.id != id);
    }

    fn show(&mut self, download: Download, result: Option<(String, Outcome)>) -> usize {
        self.toasts.retain(|toast| toast.download != download);
        self.next_id += 1;
        self.toasts.push(Toast {
            id: self.next_id,
            download,
            result,
        });
        self.next_id
    }

    fn finish(&mut self, download: Download, result: DownloadResult) -> usize {
        let id = self.show(download, Some((result.item.clone(), result.outcome)));
        self.recent.push_front(result);
        self.recent.truncate(12);
        id
    }
}

impl Reader {
    pub(super) fn download_started(&mut self, download: Download, cx: &mut Context<Self>) {
        self.notifications.show(download, None);
        cx.notify();
    }

    pub(super) fn download_finished(
        &mut self,
        download: Download,
        item: &str,
        outcome: Outcome,
        detail: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let id = self.notifications.finish(
            download,
            DownloadResult {
                item: item.into(),
                outcome,
                detail,
            },
        );

        #[cfg(windows)]
        if matches!(outcome, Outcome::Ready | Outcome::Failed)
            && self
                .main_window
                .update(cx, |_, window, _| {
                    crate::recording_indicator_native::is_foreground(window)
                })
                .ok()
                == Some(false)
        {
            let title = outcome.label(language(cx));
            let item = item.to_owned();
            cx.background_spawn(async move { windows::show(title, &item) })
                .detach();
        }

        let seconds = if outcome == Outcome::Failed { 12 } else { 7 };
        cx.spawn(async move |reader, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(seconds))
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.notifications.dismiss(id);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_download_toast(
        &self,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let toast = self.notifications.toasts.last()?;
        let id = toast.id;
        let l = language(cx);
        let p = colors(cx);
        let (title, body) = if let Some((item, outcome)) = &toast.result {
            (
                outcome.label(l),
                div().text_sm().child(item.clone()).into_any_element(),
            )
        } else {
            (
                l.text("download-notification-started"),
                self.render_active_download(toast.download, cx)?,
            )
        };
        let dismiss = crate::workspace::action(
            "dismiss-download-toast",
            l.text("dismiss-download-notification").into(),
            move |reader, cx| {
                reader.notifications.dismiss(id);
                cx.notify();
            },
            cx,
        )
        .flex_shrink_0()
        .p_1()
        .rounded_md()
        .text_color(p.muted)
        .hover(|s| s.bg(p.selected).text_color(p.text))
        .child("×");
        Some(
            div()
                .id(("download-toast", id))
                .absolute()
                .bottom(px(18.))
                .right(px(18.))
                .w(width.min(px(376.)))
                .occlude()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .bg(p.surface)
                .border_1()
                .border_color(p.border)
                .rounded_lg()
                .shadow_lg()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .id("download-toast-title")
                                .role(
                                    if toast
                                        .result
                                        .as_ref()
                                        .is_some_and(|(_, outcome)| *outcome == Outcome::Failed)
                                    {
                                        Role::Alert
                                    } else {
                                        Role::Status
                                    },
                                )
                                .aria_label(title)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(dismiss),
                )
                .child(body)
                .when(
                    !self.settings_open
                        || self.settings_section != crate::settings::Section::Downloads,
                    |card| {
                        card.child(button(
                            "toast-view-downloads",
                            l.text("view-downloads").into(),
                            move |reader, cx| {
                                reader.open_downloads(cx);
                                if reader.settings_open
                                    && reader.settings_section
                                        == crate::settings::Section::Downloads
                                {
                                    reader.notifications.dismiss(id);
                                    cx.notify();
                                }
                            },
                            cx,
                        ))
                    },
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_active_download(
        &self,
        download: Download,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match download {
            Download::Local => self
                .local_setup
                .installing()
                .then(|| self.local_setup.render_transfer(cx).into_any_element()),
            Download::Publisher => self.render_publisher_transfer(cx),
            Download::SpeechModel => self.recording.model_guide.downloading().then(|| {
                self.recording
                    .model_guide
                    .render_download(cx)
                    .into_any_element()
            }),
            Download::SpeechEngine => self.recording.engines.installing().then(|| {
                self.recording
                    .engines
                    .render_install_status(cx)
                    .into_any_element()
            }),
            Download::SlideLanguages => self.render_slide_language_transfer(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiring_a_previous_toast_preserves_a_retried_download_and_recent_activity() {
        let mut notices = Notifications::default();
        let other = notices.show(Download::SpeechModel, None);
        notices.show(Download::Local, None);
        let failed = notices.finish(
            Download::Local,
            DownloadResult {
                item: "Media decoder".into(),
                outcome: Outcome::Failed,
                detail: Some("Connection interrupted".into()),
            },
        );
        let retry = notices.show(Download::Local, None);
        notices.dismiss(failed);
        assert_eq!(notices.toasts.last().unwrap().id, retry);
        notices.dismiss(retry);
        assert_eq!(notices.toasts.last().unwrap().id, other);
        assert_eq!(
            notices.recent().next().unwrap().detail.as_deref(),
            Some("Connection interrupted")
        );
    }
}

#[cfg(windows)]
mod windows {
    use ::windows::{
        Data::Xml::Dom::XmlDocument,
        UI::Notifications::{ToastNotification, ToastNotificationManager},
        core::{HSTRING, init_mta},
    };
    use std::sync::OnceLock;

    // The Windows installer assigns this ID to the Start menu shortcut.
    const APP_ID: &str = "velopack.SonafolioDesktop";

    pub(super) fn show(title: &str, item: &str) {
        if sonafolio_app_updates::installed_version().is_some()
            && let Err(error) = send(title, item)
        {
            eprintln!("Windows notification unavailable: {error}");
        }
    }

    fn send(title: &str, item: &str) -> ::windows::core::Result<()> {
        static MTA: OnceLock<::windows::core::Result<()>> = OnceLock::new();
        MTA.get_or_init(init_mta).clone()?;
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?;
        // Windows applies notification preferences when it receives the toast.
        // Setting() can fail for a valid desktop shortcut before its first toast.
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(
            "<toast><visual><binding template=\"ToastGeneric\"><text/><text/></binding></visual><audio silent=\"true\"/></toast>",
        ))?;
        let text = document.GetElementsByTagName(&HSTRING::from("text"))?;
        text.Item(0)?.SetInnerText(&HSTRING::from(title))?;
        text.Item(1)?.SetInnerText(&HSTRING::from(item))?;
        notifier.Show(&ToastNotification::CreateToastNotification(&document)?)
    }
}
