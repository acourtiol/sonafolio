use super::{Mode, RuntimePlatform};
use crate::{Reader, appearance::language, button};
use gpui::{AnyElement, Context, Role, div, prelude::*};
use sonafolio_app_updates::runtimes::InstallProgress;
use std::sync::atomic::Ordering;

impl Reader {
    pub(crate) fn runtime_update_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let updates = &self.runtime_updates;
        if updates.settings.mode != Mode::Notify
            || updates.offers.is_empty()
            || self.settings_open
            || self.onboarding.is_some()
            || self.recording.busy_with_audio()
        {
            return None;
        }
        let label = language(cx).text("review-local-runtime-updates");
        Some(
            button(
                "review-runtime-updates",
                label.into(),
                |reader, cx| {
                    reader.show_settings(cx);
                    if reader.settings_open {
                        reader.settings_section = crate::settings::Section::Models;
                        cx.notify();
                    }
                },
                cx,
            )
            .into_any_element(),
        )
    }

    pub(crate) fn downloads_need_attention(&self) -> bool {
        self.runtime_updates.job.is_some()
            || !self.runtime_updates.requested_components.is_empty()
            || !self.runtime_updates.errors.is_empty()
            || self.local_setup.installing()
            || self.local_setup.has_download_failure()
            || self.recording.model_guide.has_download_failure()
            || self.recording.engines.installing()
            || self.recording.model_guide.downloading()
    }

    pub(crate) fn open_downloads(&mut self, cx: &mut Context<Self>) {
        if !self.settings_open {
            self.show_settings(cx);
        }
        if self.settings_open {
            self.model_library.open = false;
            self.select_settings_section(crate::settings::Section::Downloads, cx);
        }
    }

    pub(crate) fn render_component_download(&self, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let locale = language(cx);
        let id = id.to_owned();
        if let Some(offer) = self
            .runtime_updates
            .offers
            .iter()
            .find(|offer| offer.id() == id)
        {
            let revision = offer.revision();
            if !self.runtime_updates.offer_is_authorized(&id, revision) {
                let size = format!("{:.1} MB", offer.bytes() as f64 / 1_000_000.0);
                return button(
                    gpui::SharedString::from(format!("install-component-{id}")),
                    format!("{} · {} · {size}", locale.text("install"), name(&id)),
                    move |reader, cx| {
                        reader
                            .runtime_updates
                            .approved_offers
                            .insert(id.clone(), revision);
                        reader.runtime_updates.retry_after = 0;
                        reader.runtime_tick(cx);
                        cx.notify();
                    },
                    cx,
                )
                .into_any_element();
            }
        }
        if !self.runtime_updates.requested_components.contains(&id)
            && !self
                .runtime_updates
                .offers
                .iter()
                .any(|offer| offer.id() == id)
        {
            return button(
                gpui::SharedString::from(format!("find-component-download-{id}")),
                format!("{} · {}", locale.text("find-runtime-download"), name(&id)),
                move |reader, cx| reader.review_runtime_component(&id, cx),
                cx,
            )
            .into_any_element();
        }
        button(
            gpui::SharedString::from(format!("view-component-download-{id}")),
            locale.text("downloads").into(),
            Reader::open_downloads,
            cx,
        )
        .into_any_element()
    }

    pub(crate) fn render_downloads(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let l = language(cx);
        let mut rows = div().flex().flex_col().gap_4();
        if self.local_setup.installing() {
            rows = rows.child(self.local_setup.render_transfer(cx));
        }
        if self.recording.engines.installing() {
            rows = rows.child(self.recording.engines.render_install_status(cx));
        }
        if self.recording.model_guide.downloading() {
            rows = rows.child(self.recording.model_guide.render_download(cx));
        }
        rows = rows
            .children(self.local_setup.render_download_failure(cx))
            .children(self.recording.model_guide.render_download_failure(cx));
        if !self.downloads_need_attention() && self.runtime_updates.offers.is_empty() {
            rows = rows.child(l.text("no-downloads"));
        }
        if let Some(updates) = self.render_runtime_updates(cx) {
            rows = rows.child(updates);
        }
        rows
    }

    pub(crate) fn render_runtime_updates(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        RuntimePlatform::current()?;
        let locale = language(cx);

        let updates = &self.runtime_updates;
        let heading = locale.text("local-runtime-updates");
        let mut section =
            div()
                .id("runtime-updates")
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .id("runtime-updates-heading")
                        .role(Role::Heading)
                        .aria_level(3)
                        .child(heading),
                )
                .child(div().text_sm().child(
                    locale.text("download-compatible-engines-directly-from-their-publishers"),
                ));
        let policies = crate::controls::select(
            "runtime-update-policy",
            locale.text("update-policy"),
            Some(updates.settings.mode),
            [
                (Mode::Automatic, locale.text("install-while-idle")),
                (Mode::Notify, locale.text("notify-me")),
                (Mode::Manual, locale.text("check-manually")),
            ]
            .into_iter()
            .map(|(mode, label)| (mode, label.into(), true))
            .collect(),
            None,
            move |reader, mode, cx| {
                reader.runtime_updates.settings.mode = mode;
                if let Some(job) = &reader.runtime_updates.job {
                    job.cancel.store(true, Ordering::Release);
                }
                reader.runtime_updates.clear_install_approval();
                reader.runtime_updates.retry_after = 0;
                reader.save_preferences();
                cx.notify();
            },
            cx,
        );
        section = section.child(crate::controls::field(
            locale.text("update-policy"),
            policies,
        ));
        let mut actions = div().flex().flex_wrap().gap_2();
        if let Some(job) = &updates.job {
            section = section.child(if let Some((component, progress)) = &job.transfer {
                let phase = *progress.lock().unwrap_or_else(|e| e.into_inner());
                let (phase, bytes) = transfer_status(phase, locale);
                let phase = if job.cancel.load(Ordering::Acquire) {
                    locale.text("cancelling").into()
                } else {
                    phase
                };
                crate::controls::download_progress(
                    "publisher-download",
                    name(component),
                    phase,
                    bytes,
                    cx,
                )
                .into_any_element()
            } else {
                div()
                    .id("runtime-work-status")
                    .role(Role::Status)
                    .text_sm()
                    .child(locale.text(if job.checking_models {
                        "checking-model-downloads"
                    } else {
                        "checking-publishers"
                    }))
                    .into_any_element()
            });
            actions = actions.child(button(
                "cancel-runtime-update",
                locale.text("cancel").into(),
                |reader, cx| {
                    if let Some(job) = &reader.runtime_updates.job {
                        job.cancel.store(true, Ordering::Release);
                    }
                    reader.runtime_updates.clear_install_approval();
                    reader.runtime_updates.retry_after = super::now() + super::DAY;
                    cx.notify();
                },
                cx,
            ));
        } else {
            actions = actions.child(button(
                "check-runtimes",
                locale.text("check-now").into(),
                |reader, cx| {
                    reader.runtime_updates.scan_requested = true;
                    reader.runtime_updates.retry_after = 0;
                    reader.runtime_tick(cx);
                    cx.notify();
                },
                cx,
            ));
            if !updates.settings.recommended {
                actions = actions.child(button(
                    "recommended-runtime-packs",
                    locale.text("install-recommended-components").into(),
                    Reader::request_recommended_runtime_packs,
                    cx,
                ));
            }
            if !updates.offers.is_empty() {
                actions = actions.child(button(
                    "install-runtime-updates",
                    locale.text("install-available-updates").into(),
                    |reader, cx| {
                        reader.runtime_updates.approve_available_offers();
                        reader.runtime_updates.retry_after = 0;
                        reader.runtime_tick(cx);
                        cx.notify();
                    },
                    cx,
                ));
            } else if updates.settings.last_checked != 0 && updates.errors.is_empty() {
                let ago = super::now().saturating_sub(updates.settings.last_checked) / 3600;
                let checked = locale.message("last-checked-h-ago", &[("ago", (ago).to_string())]);
                section = section.child(
                    div()
                        .id("runtime-last-checked")
                        .role(Role::Status)
                        .text_sm()
                        .child(checked),
                );
            }
        }
        for offer in &updates.offers {
            let label = format!(
                "{} · {} · {:.1} MB",
                name(offer.id()),
                offer.version(),
                offer.bytes() as f64 / 1_000_000.0
            );
            section = section.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(label)
                    .when(
                        updates.job.is_none() && updates.requested_components.contains(offer.id()),
                        |row| row.child(self.render_component_download(offer.id(), cx)),
                    )
                    .when(
                        updates.job.is_none()
                            && updates.offer_is_authorized(offer.id(), offer.revision()),
                        |row| {
                            if !self.runtime_offer_ready(offer.id()) {
                                row.child(locale.text("download-awaiting-assistant-model"))
                            } else if !self.runtime_idle() {
                                row.child(locale.text("download-waiting-for-idle"))
                            } else {
                                row
                            }
                        },
                    ),
            );
        }
        if !updates.installed.is_empty() {
            let open = updates.installed_history_open;
            section = section.child(
                button(
                    "runtime-installed-history",
                    if open {
                        locale.text("hide-installed-versions").into()
                    } else {
                        locale.text("installed-versions-and-rollback").into()
                    },
                    |reader, cx| {
                        reader.runtime_updates.installed_history_open =
                            !reader.runtime_updates.installed_history_open;
                        cx.notify();
                    },
                    cx,
                )
                .aria_expanded(open),
            );
        }
        if updates.installed_history_open {
            for (index, item) in updates.installed.iter().enumerate() {
                let mut row = div().flex().flex_wrap().gap_2().items_center().child(
                    div()
                        .text_sm()
                        .child(format!("{} · {}", name(&item.id), item.version)),
                );
                if updates.job.is_none()
                    && self.runtime_idle()
                    && let Some((revision, version)) = &item.previous
                {
                    let id = item.id.clone();
                    let revision = *revision;
                    let label =
                        locale.message("view-restore", &[("version", (version).to_string())]);
                    row = row.child(button(
                        ("restore-runtime", index),
                        label,
                        move |reader, cx| reader.restore_runtime(id.clone(), revision, cx),
                        cx,
                    ));
                }
                section = section.child(row);
            }
        }
        for id in &updates.requested_components {
            if updates.offers.iter().any(|offer| offer.id() == id) {
                continue;
            }
            let error = updates
                .errors
                .iter()
                .find_map(|error| error.strip_prefix(&format!("{id} · ")));
            let message = error.unwrap_or_else(|| {
                if updates.job.is_some() || updates.scan_requested {
                    locale.text("checking-publishers")
                } else if id.starts_with("speech-")
                    && super::health::local_whisper_candidates()
                        .is_ok_and(|models| models.is_empty())
                {
                    locale.text("download-awaiting-whisper-model")
                } else {
                    locale.text("download-no-compatible-offer")
                }
            });
            let id = id.clone();
            section = section.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(format!("{} · {message}", name(&id)))
                    .when(updates.job.is_none() && !updates.scan_requested, |row| {
                        row.child(button(
                            gpui::SharedString::from(format!("retry-component-{id}")),
                            locale.text("retry").into(),
                            move |reader, cx| reader.review_runtime_component(&id, cx),
                            cx,
                        ))
                    }),
            );
        }
        for error in &updates.errors {
            if !updates
                .requested_components
                .iter()
                .any(|id| error.starts_with(&format!("{id} · ")))
            {
                section = section.child(div().text_sm().child(error.clone()));
            }
        }
        Some(section.child(actions).into_any_element())
    }
}
fn name(id: &str) -> &str {
    match id {
        "speakers" => "Sherpa-ONNX",
        "speech-openvino" => "Intel OpenVINO",
        "speech-cpu" => "Whisper CPU",
        "speech-metal" => "Whisper Metal",
        "speech-coreml" => "Whisper Core ML",
        "speech-vulkan" => "Whisper Vulkan (Unsloth)",
        id if id.starts_with("speech-rocm-") => "Whisper ROCm (Unsloth)",
        "speech-cuda" => "Whisper CUDA",
        "speech-fastflowlm" => "AMD FastFlowLM",
        "assistant-vulkan" => "llama.cpp Vulkan",
        "assistant-cuda" => "llama.cpp CUDA",
        id if id == "assistant-rocm" || id.starts_with("assistant-rocm-") => "llama.cpp ROCm",
        "assistant-metal" => "llama.cpp Metal",
        "assistant-cpu" => "llama.cpp CPU",
        "media-ffmpeg" => "FFmpeg",
        other => other,
    }
}

pub(super) fn phase_label(
    phase: InstallProgress,
    locale: crate::appearance::Language,
) -> &'static str {
    locale.text(match phase {
        InstallProgress::Preparing => "checking-publishers",
        InstallProgress::Downloading { .. } => "downloading-2",
        InstallProgress::Verifying => "verifying-2",
        InstallProgress::Extracting => "download-extracting",
        InstallProgress::Testing => "download-testing",
        InstallProgress::Activating => "download-activating",
    })
}

pub(crate) fn transfer_status(
    phase: InstallProgress,
    locale: crate::appearance::Language,
) -> (String, Option<(u64, u64)>) {
    let label = phase_label(phase, locale);
    if let InstallProgress::Downloading { received, total } = phase {
        (
            format!(
                "{label} · {:.1} / {:.1} MB",
                received as f64 / 1_000_000.,
                total as f64 / 1_000_000.
            ),
            Some((received, total)),
        )
    } else {
        (label.into(), None)
    }
}
