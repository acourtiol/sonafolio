use crate::{
    Reader,
    model_guide::{default_models, qualify_publisher_model},
};
use gpui::{Context, prelude::*};
use sonafolio_speech::{
    catalog::{Family, installed_models},
    refresh_whisper_model,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use super::{DAY, Job, Mode, Settings, now};

fn due(settings: &Settings, current: u64, retry: u64) -> bool {
    settings.mode == Mode::Automatic
        && current >= retry
        && (settings.last_model_check > current
            || current.saturating_sub(settings.last_model_check) >= DAY)
}

impl Reader {
    pub(crate) fn checking_managed_models(&self) -> bool {
        self.runtime_updates
            .job
            .as_ref()
            .is_some_and(|job| job.checking_models)
    }

    pub(super) fn check_managed_models_when_due(&mut self, cx: &mut Context<Self>) -> bool {
        let current = now();
        if self.loading
            || !due(
                &self.runtime_updates.settings,
                current,
                self.runtime_updates.next_model_check,
            )
        {
            return false;
        }
        let Some((directory, engine)) = default_models().zip(self.recording.engines.cpu_engine())
        else {
            return false;
        };
        if self.recording.model_runtime().0
            || !self.recording.model_guide.has_managed_whisper(&directory)
        {
            return false;
        }
        self.runtime_updates.next_model_check = current.saturating_add(3600);
        let cancel = Arc::new(AtomicBool::new(false));
        self.runtime_updates.job = Some(Job {
            cancel: cancel.clone(),
            installing: true,
            checking_models: true,
            transfer: None,
        });
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let job_cancel = Arc::clone(&cancel);
            let (changed, checked_all) = cx
                .background_spawn(async move {
                    let installed = installed_models(&directory, false);
                    let families = Family::ALL.into_iter().filter(|family| {
                        *family != Family::Parakeet
                            && installed.iter().any(|model| {
                                model.family == *family && model.download_bytes().is_some()
                            })
                    });
                    let mut changed = false;
                    let mut checked = false;
                    let mut failed = false;
                    for family in families {
                        if cancel.load(Ordering::Acquire) {
                            return (changed, false);
                        }
                        match refresh_whisper_model(
                            family,
                            &directory,
                            &cancel,
                            &AtomicU64::new(0),
                            |path| qualify_publisher_model(&engine.path, path, &cancel),
                        ) {
                            Ok(updated) => {
                                checked = true;
                                changed |= updated;
                            }
                            Err(_) => failed = true,
                        }
                    }
                    (changed, checked && !failed)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                if !reader
                    .runtime_updates
                    .job
                    .as_ref()
                    .is_some_and(|job| Arc::ptr_eq(&job.cancel, &job_cancel))
                {
                    return;
                }
                reader.runtime_updates.job = None;
                if checked_all {
                    reader.runtime_updates.settings.last_model_check = now();
                    reader.save_preferences();
                }
                if changed {
                    reader.scan_models(cx);
                    reader.refresh_model_library(cx);
                }
                cx.notify();
            });
        })
        .detach();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_checks_follow_idle_policy_and_daily_cadence() {
        let mut settings = Settings {
            mode: Mode::Automatic,
            ..Settings::default()
        };
        assert!(due(&settings, DAY, 0));
        assert!(!due(&settings, DAY, DAY + 3600));
        settings.last_model_check = DAY;
        assert!(!due(&settings, DAY * 2 - 1, 0));
        assert!(due(&settings, DAY * 2, 0));
        settings.mode = Mode::Manual;
        assert!(!due(&settings, DAY * 2, 0));
        settings.mode = Mode::Notify;
        assert!(!due(&settings, DAY * 2, 0));
    }
}
