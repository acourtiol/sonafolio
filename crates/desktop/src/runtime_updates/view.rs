use super::{Mode, RuntimePlatform};
use crate::{
    Reader,
    appearance::{colors, language},
    button,
};
use gpui::{AnyElement, Context, Role, div, prelude::*};
use sonafolio_app_updates::runtimes::InstallProgress;
use std::sync::atomic::Ordering;

impl Reader {
    pub(crate) fn render_publisher_transfer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let job = self.runtime_updates.job.as_ref()?;
        let (component, progress) = job.transfer.as_ref()?;
        let locale = language(cx);
        let phase = *progress.lock().unwrap_or_else(|e| e.into_inner());
        let (phase, bytes) = transfer_status(phase, locale);
        let (phase, bytes) = if job.cancel.load(Ordering::Acquire) {
            (locale.text("cancelling").into(), None)
        } else {
            (phase, bytes)
        };
        Some(
            crate::controls::download_progress(
                "publisher-download",
                name(component),
                phase,
                bytes,
                cx,
            )
            .into_any_element(),
        )
    }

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
                Reader::open_downloads,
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
            || self.downloading_slide_languages()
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
                let size = crate::model_guide::size_label(offer.bytes(), locale);
                return button(
                    gpui::SharedString::from(format!("install-component-{id}")),
                    format!("{} {} ({size})", locale.text("install"), name(&id)),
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
                format!("{} ({})", locale.text("find-runtime-download"), name(&id)),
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
        let p = colors(cx);
        let heading = |id, label: &'static str| {
            div()
                .id(id)
                .role(Role::Heading)
                .aria_level(3)
                .aria_label(label)
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(label)
        };
        let runtime = &self.runtime_updates;
        let mut active = div()
            .id("downloads-active")
            .flex()
            .flex_col()
            .gap_3()
            .child(heading(
                "downloads-active-heading",
                l.text("downloads-active"),
            ));
        let mut has_active = false;
        if self.local_setup.installing() {
            active = active.child(self.local_setup.render_transfer(cx));
            has_active = true;
        }
        if self.recording.engines.installing() {
            active = active.child(self.recording.engines.render_install_status(cx));
            has_active = true;
        }
        if self.recording.model_guide.downloading() {
            active = active.child(self.recording.model_guide.render_download(cx));
            has_active = true;
        }
        if let Some(transfer) = self.render_slide_language_transfer(cx) {
            active = active.child(transfer);
            has_active = true;
        }
        if let Some(job) = &runtime.job {
            if let Some(transfer) = self.render_publisher_transfer(cx) {
                active = active.child(transfer);
            } else {
                active = active.child(
                    div()
                        .id("runtime-work-status")
                        .role(Role::Status)
                        .text_sm()
                        .child(l.text(if job.checking_models {
                            "checking-model-downloads"
                        } else {
                            "checking-publishers"
                        })),
                );
            }
            active = active.child(button(
                "cancel-runtime-update",
                l.text("cancel").into(),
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
            has_active = true;
        }
        if !has_active {
            active = active.child(
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child(l.text("downloads-none-active")),
            );
        }

        let mut available = div()
            .id("downloads-available")
            .flex()
            .flex_col()
            .gap_4()
            .border_t_1()
            .border_color(p.border)
            .pt_5()
            .child(heading(
                "downloads-available-heading",
                l.text("downloads-available"),
            ))
            .children(self.local_setup.render_download_failure(cx))
            .children(self.recording.model_guide.render_download_failure(cx));
        if let Some(updates) = self.render_runtime_updates(cx) {
            available = available.child(updates);
        }

        let mut recent = div()
            .id("downloads-recent")
            .flex()
            .flex_col()
            .gap_3()
            .border_t_1()
            .border_color(p.border)
            .pt_5()
            .child(heading(
                "downloads-recent-heading",
                l.text("downloads-recent"),
            ));
        let mut has_recent = false;
        for (index, item) in self.notifications.recent().enumerate() {
            has_recent = true;
            let outcome = item.outcome.label(l);
            let detail = item.detail.as_deref().unwrap_or_default();
            recent = recent.child(
                div()
                    .id(("recent-download", index))
                    .role(Role::Group)
                    .aria_label(format!("{}, {outcome}", item.item))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .bg(p.surface)
                    .rounded_md()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(item.item.clone()),
                            )
                            .child(div().text_sm().text_color(p.muted).child(outcome)),
                    )
                    .when(!detail.is_empty(), |row| {
                        row.child(div().text_sm().text_color(p.muted).child(detail.to_owned()))
                    }),
            );
        }

        div()
            .id("downloads-page")
            .flex()
            .flex_col()
            .gap_6()
            .when(has_active && runtime.planned_bytes > 0, |v| {
                v.child(l.message(
                    "estimated-download",
                    &[(
                        "value1",
                        crate::model_guide::size_label(runtime.planned_bytes, l),
                    )],
                ))
            })
            .when(
                runtime.settings.setup_paused && runtime.settings.mode == Mode::Automatic,
                |v| {
                    v.child(button(
                        "resume-automatic",
                        l.text("resume-setup").into(),
                        |r, c| {
                            r.runtime_updates.settings.setup_paused = false;
                            r.runtime_updates.planned = false;
                            r.save_preferences();
                            r.runtime_tick(c);
                            c.notify();
                        },
                        cx,
                    ))
                },
            )
            .child(active)
            .when(has_recent, |page| page.child(recent))
            .child(available)
    }

    pub(crate) fn render_runtime_updates(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        RuntimePlatform::current()?;
        let locale = language(cx);

        let updates = &self.runtime_updates;
        let heading = locale.text("local-runtime-updates");
        let p = colors(cx);
        let mut section = div().id("runtime-updates").flex().flex_col().gap_4().child(
            crate::controls::action_row()
                .child(
                    div()
                        .id("runtime-updates-heading")
                        .role(Role::Heading)
                        .aria_level(4)
                        .aria_label(heading)
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(heading),
                )
                .child(crate::controls::help(
                    "runtime-origin",
                    locale.text("download-compatible-engines-directly-from-their-publishers"),
                    cx,
                )),
        );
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
                if mode == Mode::Automatic {
                    reader.runtime_updates.planned = false;
                    reader.runtime_updates.settings.setup_paused = false;
                }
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
        let mut actions = crate::controls::action_row();
        if updates.job.is_none() {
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
        section = section.child(actions);
        for offer in &updates.offers {
            let size = format!(
                "{}, {:.1} MB",
                offer.version(),
                offer.bytes() as f64 / 1_000_000.0
            );
            section = section.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(name(offer.id()).to_owned()),
                            )
                            .child(div().text_xs().text_color(p.muted).child(size)),
                    )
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
                        locale.text("installed-versions").into()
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
                let label = if item.id == "speech-cpu"
                    && updates.installed.iter().any(|i| i.id == "speech-metal")
                {
                    locale.text("whisper-cpu-alternative")
                } else {
                    name(&item.id)
                };
                let mut row = crate::controls::action_row()
                    .justify_between()
                    .py_2()
                    .border_t_1()
                    .border_color(crate::appearance::colors(cx).border)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .max_w_full()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(label.to_owned()),
                            )
                            .child(crate::controls::metadata(
                                vec![
                                    item.version.to_string(),
                                    crate::model_guide::size_label(item.bytes, locale),
                                ],
                                cx,
                            )),
                    );
                if updates.job.is_none() && self.runtime_idle() {
                    let id = item.id.clone();
                    let revision = item.revision;
                    let confirming = updates.removing.as_ref() == Some(&id);
                    row = row.child(button(
                        ("remove-pack", index),
                        locale
                            .text(if confirming {
                                "move-to-trash"
                            } else {
                                "remove"
                            })
                            .into(),
                        move |reader, cx| reader.remove_pack(id.clone(), revision, cx),
                        cx,
                    ));
                    if confirming {
                        row = row.child(button(
                            ("keep-pack", index),
                            locale.text("cancel").into(),
                            |reader, cx| {
                                reader.runtime_updates.removing = None;
                                cx.notify();
                            },
                            cx,
                        ));
                    }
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
                .find_map(|error| error.strip_prefix(&format!("{id}, ")));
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
                    .child(format!("{}, {message}", name(&id)))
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
                .any(|id| error.starts_with(&format!("{id}, ")))
            {
                section = section.child(div().text_sm().child(error.clone()));
            }
        }
        Some(section.into_any_element())
    }
}
pub(crate) fn name(id: &str) -> &str {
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
        "assistant-hexagon" => "llama.cpp Hexagon NPU",
        "speech-hexagon" => "Whisper Hexagon NPU",
        "assistant-opencl" => "llama.cpp Adreno GPU",
        "speech-opencl" => "Whisper Adreno GPU",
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
                "{label}, {:.1} / {:.1} MB",
                received as f64 / 1_000_000.,
                total as f64 / 1_000_000.
            ),
            Some((received, total)),
        )
    } else {
        (label.into(), None)
    }
}
