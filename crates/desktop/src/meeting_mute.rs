use crate::{
    Reader,
    appearance::{colors, language},
    button,
};
use gpui::{AnyElement, Context, Role, div, prelude::*, px};
use sonafolio_recorder::{
    MeetingAppMute, MeetingMicrophoneState, MeetingMuteAccess, meeting_app_mute,
    meeting_mute_access, request_meeting_mute_access,
};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const MISMATCH_DEBOUNCE: Duration = Duration::from_secs(5);
const MAX_READING_GAP: Duration = Duration::from_secs(5);

fn app_muted(reading: &MeetingAppMute) -> bool {
    reading.state == MeetingMicrophoneState::Muted
}

#[derive(Default)]
struct MuteComparison {
    pending: Option<Observation>,
}

struct Observation {
    reading: MeetingAppMute,
    since: Instant,
    last_seen: Instant,
}

impl MuteComparison {
    fn observe(&mut self, reading: Option<MeetingAppMute>, local_muted: bool, now: Instant) {
        let Some(reading) = reading.filter(|reading| app_muted(reading) != local_muted) else {
            self.pending = None;
            return;
        };
        match &mut self.pending {
            Some(pending)
                if pending.reading == reading
                    && now.duration_since(pending.last_seen) <= MAX_READING_GAP =>
            {
                pending.last_seen = now;
            }
            _ => {
                self.pending = Some(Observation {
                    reading,
                    since: now,
                    last_seen: now,
                })
            }
        }
    }

    fn current(&self, local_muted: bool, now: Instant) -> Option<&MeetingAppMute> {
        let pending = self.pending.as_ref()?;
        (app_muted(&pending.reading) != local_muted
            && now.duration_since(pending.last_seen) <= MAX_READING_GAP
            && pending.last_seen.duration_since(pending.since) >= MISMATCH_DEBOUNCE)
            .then_some(&pending.reading)
    }
}

pub(super) struct MeetingMuteReminder {
    pub enabled: bool,
    pub auto_mute: bool,
    // Preserve a manual unmute until the app reports another mute transition.
    muted_app: Option<String>,
    access: MeetingMuteAccess,
    revision: u64,
    comparison: MuteComparison,
}

impl MeetingMuteReminder {
    pub fn new(enabled: bool, auto_mute: bool) -> Self {
        Self {
            enabled,
            auto_mute,
            muted_app: None,
            access: meeting_mute_access(),
            revision: 0,
            comparison: MuteComparison::default(),
        }
    }

    pub fn reset(&mut self) {
        self.muted_app = None;
        self.invalidate_reading();
    }

    pub fn invalidate_reading(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.comparison.pending = None;
    }

    pub(super) fn observe(&mut self, reading: Option<MeetingAppMute>, local_muted: bool) -> bool {
        let mute = if self.auto_mute
            && let Some(signal) = &reading
        {
            let new_mute = app_muted(signal) && self.muted_app.as_ref() != Some(&signal.app);
            self.muted_app = app_muted(signal).then(|| signal.app.clone());
            new_mute && !local_muted
        } else {
            false
        };
        if self.enabled {
            self.comparison
                .observe(reading, local_muted, Instant::now());
        }
        mute
    }

    pub fn current(&self, muted: bool) -> Option<&MeetingAppMute> {
        self.comparison.current(muted, Instant::now())
    }

    pub fn message(&self, muted: bool, locale: crate::appearance::Language) -> Option<String> {
        self.current(muted)
            .map(|reading| mute_message(reading, locale))
    }

    pub fn render_banner(&self, muted: bool, cx: &mut Context<Reader>) -> Option<AnyElement> {
        let reading = self.current(muted)?.clone();
        let locale = language(cx);
        let palette = colors(cx);
        let desired = app_muted(&reading);
        let message = mute_message(&reading, locale);
        let action = if desired {
            locale.text("mute-in-sonafolio")
        } else {
            locale.text("unmute-in-sonafolio")
        };
        let revision = self.revision;
        Some(
            div()
                .id("meeting-mute-reminder")
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .p_2()
                .rounded_md()
                .bg(palette.surface)
                .border_1()
                .border_color(palette.warning)
                .child(
                    div()
                        .id("meeting-mute-status")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .flex_1()
                        .min_w(px(224.))
                        .text_sm()
                        .child(message),
                )
                .child(button(
                    "meeting-mute-action",
                    action.to_owned(),
                    move |reader, cx| {
                        let Some(local_muted) = reader.recording.microphone_for_meeting_reminder()
                        else {
                            return;
                        };
                        let reminder = &reader.meeting_mute;
                        if reminder.revision == revision
                            && reminder.current(local_muted) == Some(&reading)
                        {
                            reader.set_recording_microphone(Some(desired), cx);
                        }
                    },
                    cx,
                ))
                .into_any_element(),
        )
    }
}

fn mute_message(reading: &MeetingAppMute, locale: crate::appearance::Language) -> String {
    let app = &reading.app;
    if app_muted(reading) {
        locale.message(
            "your-mic-appears-muted-in-sonafolio-is",
            &[("app", (app).to_string())],
        )
    } else {
        locale.message(
            "your-mic-appears-live-in-your-microphone",
            &[("app", (app).to_string())],
        )
    }
}

impl Reader {
    pub(super) fn monitor_meeting_mute(&mut self, cx: &mut Context<Self>) {
        if self.meeting_mute.access == MeetingMuteAccess::Unsupported {
            return;
        }
        cx.spawn(async move |reader, cx| {
            let mut interval = POLL_INTERVAL;
            loop {
                cx.background_executor().timer(interval).await;
                interval = POLL_INTERVAL;
                let Ok(revision) = reader.update(cx, |reader, cx| {
                    if reader.settings_open {
                        reader.refresh_meeting_mute_access(meeting_mute_access(), cx);
                    }
                    ((reader.meeting_mute.enabled || reader.meeting_mute.auto_mute)
                        && !reader.chrome_owns_recording()
                        && matches!(
                            reader.meeting_mute.access,
                            MeetingMuteAccess::Available | MeetingMuteAccess::PerApplication
                        )
                        && reader.recording.microphone_for_meeting_reminder().is_some())
                    .then_some((reader.meeting_mute.revision, reader.meeting_mute.auto_mute))
                }) else {
                    break;
                };
                let Some((revision, auto_mute)) = revision else {
                    continue;
                };
                if auto_mute {
                    interval = Duration::from_millis(500);
                }
                let reading = cx.background_spawn(async { meeting_app_mute() }).await;
                if reader
                    .update(cx, |reader, cx| {
                        if reader.meeting_mute.revision == revision
                            && !reader.chrome_owns_recording()
                            && let Some(local_muted) =
                                reader.recording.microphone_for_meeting_reminder()
                        {
                            if reader.meeting_mute.observe(reading, local_muted) {
                                reader.set_recording_microphone(Some(true), cx);
                            }
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn refresh_meeting_mute_access(&mut self, access: MeetingMuteAccess, cx: &mut Context<Self>) {
        if self.meeting_mute.access != access {
            self.meeting_mute.access = access;
            self.meeting_mute.reset();
            cx.notify();
        }
    }

    pub(super) fn render_meeting_mute_settings(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let locale = language(cx);
        let heading = locale.text("meeting-microphone-reminder");
        let choices = crate::controls::switch(
            "meeting-mute-reminders",
            heading,
            self.meeting_mute.enabled,
            |reader, enabled, cx| {
                reader.meeting_mute.enabled = enabled;
                reader.meeting_mute.reset();
                reader.status.clear();
                reader.save_preferences();
                cx.notify();
            },
            cx,
        )
        .into_any_element();
        let mut settings = div()
            .id("meeting-mute-settings")
            .role(Role::Group)
            .aria_label(heading)
            .flex()
            .flex_col()
            .gap_2()
            .child(div().flex().items_center().gap_2().child(choices).child(
                crate::controls::help(
                    "mute-help",
                    locale.text("while-recording-get-a-reminder-when-your"),
                    cx,
                ),
            ));
        settings = settings.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(crate::controls::switch(
                    "mute-with-meeting",
                    locale.text("mute-with-meeting"),
                    self.meeting_mute.auto_mute,
                    |reader, enabled, cx| {
                        reader.meeting_mute.auto_mute = enabled;
                        reader.meeting_mute.reset();
                        reader.save_preferences();
                        cx.notify();
                    },
                    cx,
                ))
                .child(crate::controls::help(
                    "auto-mute-help",
                    locale.text("mute-with-meeting-help"),
                    cx,
                )),
        );
        let monitoring = self.meeting_mute.enabled || self.meeting_mute.auto_mute;
        if monitoring && self.meeting_mute.access == MeetingMuteAccess::PermissionRequired {
            settings = settings
                .child(
                    div()
                        .text_sm()
                        .child(locale.text("allow-sonafolio-to-read-supported-meeting-controls")),
                )
                .child(div().flex().child(button(
                    "meeting-mute-access",
                    locale.text("request-accessibility-access").into(),
                    |reader, cx| {
                        reader.refresh_meeting_mute_access(request_meeting_mute_access(), cx)
                    },
                    cx,
                )));
        }
        if monitoring && self.meeting_mute.access == MeetingMuteAccess::PerApplication {
            settings = settings.child(div().text_sm().child(locale.text("mac-scoped-help")));
        }
        Some(settings.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(app: &str, state: MeetingMicrophoneState) -> MeetingAppMute {
        MeetingAppMute {
            app: app.into(),
            state,
        }
    }

    #[test]
    fn mute_is_opt_in_one_way_and_respects_manual_override() {
        let muted = || Some(sample("Teams", MeetingMicrophoneState::Muted));
        let live = || Some(sample("Teams", MeetingMicrophoneState::Live));
        let mut monitor = MeetingMuteReminder::new(false, false);
        assert!(!monitor.observe(muted(), false));
        monitor.auto_mute = true;
        assert!(monitor.observe(muted(), false));
        monitor.invalidate_reading();
        assert!(!monitor.observe(None, false));
        assert!(!monitor.observe(muted(), false));
        assert!(!monitor.observe(live(), true));
        assert!(!monitor.observe(muted(), true));
        assert!(!monitor.observe(live(), false));
        assert!(monitor.observe(muted(), false));
        monitor.reset();
        assert!(monitor.observe(muted(), false));
    }

    #[test]
    fn requires_consecutive_readings_for_both_mismatches() {
        let at = Instant::now();
        let mut comparison = MuteComparison::default();
        for (state, local_muted) in [
            (MeetingMicrophoneState::Muted, false),
            (MeetingMicrophoneState::Live, true),
        ] {
            let reading = sample("Webex", state);
            for secs in [0, 2, 4] {
                let now = at + Duration::from_secs(secs);
                comparison.observe(Some(reading.clone()), local_muted, now);
                assert!(comparison.current(local_muted, now).is_none());
            }
            let now = at + Duration::from_secs(6);
            comparison.observe(Some(reading.clone()), local_muted, now);
            assert_eq!(comparison.current(local_muted, now), Some(&reading));
            // A local acknowledgement invalidates the displayed button before another scan.
            assert!(comparison.current(!local_muted, now).is_none());
            comparison.observe(Some(reading), !local_muted, now);
            assert!(comparison.pending.is_none());
        }
    }

    #[test]
    fn uncertainty_and_a_change_of_app_break_the_debounce() {
        let at = Instant::now();
        let mut comparison = MuteComparison::default();
        let webex = sample("Webex", MeetingMicrophoneState::Muted);
        let teams = sample("Teams", MeetingMicrophoneState::Muted);
        comparison.observe(Some(webex.clone()), false, at);
        comparison.observe(None, false, at + Duration::from_secs(4));
        comparison.observe(Some(webex.clone()), false, at + Duration::from_secs(5));
        comparison.observe(Some(teams.clone()), false, at + Duration::from_secs(9));
        comparison.observe(Some(teams.clone()), false, at + Duration::from_secs(11));
        assert!(
            comparison
                .current(false, at + Duration::from_secs(12))
                .is_none()
        );
        comparison.observe(Some(teams.clone()), false, at + Duration::from_secs(14));
        assert_eq!(
            comparison.current(false, at + Duration::from_secs(14)),
            Some(&teams)
        );
        comparison.observe(None, false, at + Duration::from_secs(15));
        assert!(
            comparison
                .current(false, at + Duration::from_secs(15))
                .is_none()
        );
    }

    #[test]
    fn an_expired_mismatch_cannot_be_acted_on_or_revived_by_one_reading() {
        let at = Instant::now();
        let reading = sample("Teams", MeetingMicrophoneState::Live);
        let mut comparison = MuteComparison::default();
        for secs in [0, 2, 4, 6] {
            comparison.observe(Some(reading.clone()), true, at + Duration::from_secs(secs));
        }
        assert!(
            comparison
                .current(true, at + Duration::from_secs(6))
                .is_some()
        );
        let after_gap = at + Duration::from_secs(12);
        assert!(comparison.current(true, after_gap).is_none());
        comparison.observe(Some(reading), true, after_gap);
        assert!(comparison.current(true, after_gap).is_none());
    }
}
