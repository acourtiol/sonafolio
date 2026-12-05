use super::{Mode, RuntimePlatform};
use crate::{Reader, appearance::language, button};
use gpui::{AnyElement, Context, Role, div, prelude::*};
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
            section = section.child(
                div()
                    .id("runtime-work-status")
                    .role(Role::Status)
                    .text_sm()
                    .child(if job.installing {
                        locale.text("downloading-and-testing-on-this-device")
                    } else {
                        locale.text("checking-publishers")
                    }),
            );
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
            section = section.child(div().text_sm().child(label));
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
        for error in &updates.errors {
            section = section.child(div().text_sm().child(error.clone()));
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
        "assistant-rocm" => "llama.cpp ROCm",
        "assistant-metal" => "llama.cpp Metal",
        "assistant-cpu" => "llama.cpp CPU",
        "media-ffmpeg" => "FFmpeg",
        other => other,
    }
}
