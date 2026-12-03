use crate::{
    Reader,
    appearance::{colors, language},
    button,
    settings::option,
};
use gpui::{AnyElement, Context, Role, div, prelude::*, px};
use localscribe_recorder::{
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
    access: MeetingMuteAccess,
    revision: u64,
    comparison: MuteComparison,
}

impl MeetingMuteReminder {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            access: meeting_mute_access(),
            revision: 0,
            comparison: MuteComparison::default(),
        }
    }

    pub fn reset(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.comparison.pending = None;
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
            locale.pick("Mute in LocalScribe", "Couper le micro dans LocalScribe")
        } else {
            locale.pick(
                "Unmute in LocalScribe",
                "Réactiver le micro dans LocalScribe",
            )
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
        locale.pick(
            format!(
                "Your mic appears muted in {app}. LocalScribe is still recording your microphone."
            ),
            format!(
                "Votre micro semble coupé dans {app}. LocalScribe enregistre toujours votre micro."
            ),
        )
    } else {
        locale.pick(
            format!("Your mic appears live in {app}. Your microphone is muted in LocalScribe."),
            format!("Votre micro semble actif dans {app}. Votre micro est coupé dans LocalScribe."),
        )
    }
}

impl Reader {
    pub(super) fn monitor_meeting_mute(&mut self, cx: &mut Context<Self>) {
        if self.meeting_mute.access == MeetingMuteAccess::Unsupported {
            return;
        }
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let Ok(revision) = reader.update(cx, |reader, cx| {
                    if reader.settings_open {
                        reader.refresh_meeting_mute_access(meeting_mute_access(), cx);
                    }
                    (reader.meeting_mute.enabled
                        && reader.meeting_mute.access == MeetingMuteAccess::Available
                        && reader.recording.microphone_for_meeting_reminder().is_some())
                    .then_some(reader.meeting_mute.revision)
                }) else {
                    break;
                };
                let Some(revision) = revision else {
                    continue;
                };
                let reading = cx.background_spawn(async { meeting_app_mute() }).await;
                if reader
                    .update(cx, |reader, cx| {
                        if reader.meeting_mute.revision == revision
                            && let Some(local_muted) =
                                reader.recording.microphone_for_meeting_reminder()
                        {
                            reader.meeting_mute.comparison.observe(
                                reading,
                                local_muted,
                                Instant::now(),
                            );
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
        if self.meeting_mute.access == MeetingMuteAccess::Unsupported {
            return None;
        }
        let locale = language(cx);
        let heading = locale.pick("Meeting microphone reminder", "Rappel du micro en réunion");
        let mut choices = div().flex().flex_wrap().gap_2();
        for (index, (enabled, label)) in [
            (true, locale.pick("Show reminders", "Afficher les rappels")),
            (false, locale.pick("Hide reminders", "Masquer les rappels")),
        ]
        .into_iter()
        .enumerate()
        {
            choices = choices.child(option(
                ("meeting-mute-reminders", index),
                label,
                self.meeting_mute.enabled == enabled,
                move |reader, cx| {
                    reader.meeting_mute.enabled = enabled;
                    reader.meeting_mute.reset();
                    reader.status.clear();
                    reader.save_preferences();
                    cx.notify();
                },
                cx,
            ));
        }
        let mut settings = div()
            .id("meeting-mute-settings")
            .role(Role::Group)
            .aria_label(heading)
            .flex()
            .flex_col()
            .gap_2()
            .child(div().id("meeting-mute-heading").role(Role::Heading).aria_level(3).child(heading))
            .child(div().text_sm().child(locale.pick(
                "While recording, get a reminder when your microphone is muted in only one app.",
                "Pendant l’enregistrement, recevez un rappel si votre micro est coupé dans une seule des deux applications.",
            )))
            .child(choices);
        if self.meeting_mute.enabled
            && self.meeting_mute.access == MeetingMuteAccess::PermissionRequired
        {
            settings = settings
                .child(div().text_sm().child(locale.pick(
                    "Allow LocalScribe to read supported meeting controls in System Settings → Privacy & Security → Accessibility.",
                    "Autorisez LocalScribe à lire les commandes de réunion compatibles dans Réglages Système → Confidentialité et sécurité → Accessibilité.",
                )))
                .child(div().flex().child(button(
                    "meeting-mute-access",
                    locale.pick("Request Accessibility access", "Demander l’accès à l’accessibilité").into(),
                    |reader, cx| reader.refresh_meeting_mute_access(request_meeting_mute_access(), cx),
                    cx,
                )));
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
