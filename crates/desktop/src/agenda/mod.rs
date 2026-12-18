mod access;

pub(crate) const DIRECT_DRIVE_AVAILABLE: bool = false;
const SITE: &str = "https://sonafolio.acourtiol.com/";

mod automatic;
mod drive;
mod prep;
mod store;
mod view;

use super::{
    Reader,
    appearance::{Language, language},
    assistant_queue::JobHandle,
    library_tools::LibraryTools,
    preferences::preference_file,
    text_entry::TextEntry,
};
use chrono::{DateTime, Local, NaiveDate, Utc};
use gpui::{AppContext, Context, Entity, Task};
use sonafolio_google::{DriveBackup, Scope};
use sonafolio_notebook::{NotebookListing, calendar_import::feed::Meeting};
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use store::{Cache, Connection, Method};

struct Operation {
    flag: Arc<AtomicBool>,
    label: String,
    automatic_backup: bool,
    disconnecting: bool,
}
impl Drop for Operation {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Release);
    }
}

pub(super) struct Agenda {
    path: Option<PathBuf>,
    cache: Cache,
    providers: std::collections::HashMap<String, &'static str>,
    selected: Option<String>,
    filter: Filter,
    undo: Option<String>,
    visible_count: usize,
    scroll: gpui::ScrollHandle,
    input: Entity<TextEntry>,
    source_filter: Entity<TextEntry>,
    feed_form: bool,
    source_list: Vec<NotebookListing>,
    series_follow_up: Vec<prep::SeriesFollowUp>,
    source_root: Option<PathBuf>,
    selected_sources: Vec<String>,
    manual_context: bool,
    choosing_sources: bool,
    calendar_op: Option<Operation>,
    drive_op: Option<Operation>,
    prep_job: Option<JobHandle>,
    calendar_message: String,
    drive_message: String,
    timer: Option<Task<()>>,
    backup_timer: Option<Task<()>>,
    calendar_locked: bool,
    drive_locked: bool,
    last_refresh_attempt: Option<std::time::Instant>,
    backups: Vec<DriveBackup>,
    upload: Option<(PathBuf, String)>,
}

impl Agenda {
    pub(super) fn update_busy(&self) -> bool {
        self.drive_op.is_some() || self.calendar_op.is_some() || self.prep_job.is_some()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    Calls,
    All,
    Hidden,
}

fn links(m: &Meeting) -> impl Iterator<Item = String> + '_ {
    let mut finder = linkify::LinkFinder::new();
    finder.kinds(&[linkify::LinkKind::Url]);
    m.join_url
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(m.description.as_str()))
        .flat_map(move |text| {
            finder
                .links(text)
                .map(|link| link.as_str().replace("&amp;", "&"))
                .collect::<Vec<_>>()
        })
}
fn call_provider(m: &Meeting) -> Option<&'static str> {
    links(m).find_map(|s| {
        let identity = sonafolio_browser_bridge::meeting_identity(&s)?;
        Some(if identity.starts_with("Zoom") {
            "Zoom"
        } else if identity.starts_with("meet.google.com") {
            "Google Meet"
        } else {
            "Teams"
        })
    })
}
fn providers(cache: &Cache) -> std::collections::HashMap<String, &'static str> {
    cache
        .meetings
        .iter()
        .filter_map(|m| Some((m.id.clone(), call_provider(m)?)))
        .collect()
}

impl Agenda {
    pub(crate) fn imminent_meetings(&self, now: i64) -> impl Iterator<Item = (i64, &str)> {
        self.meetings().iter().filter_map(move |meeting| {
            if self.cache.calendar.is_none()
                || self.hidden_key(meeting).is_some()
                || !self.providers.contains_key(&meeting.id)
                || meeting.all_day
                || meeting.id.trim().is_empty()
            {
                return None;
            }
            let start = event_instant(meeting, false)?;
            let end = event_instant(meeting, true)?;
            (now < start && start <= now.saturating_add(600) && start < end)
                .then_some((start, meeting.id.as_str()))
        })
    }

    pub(crate) fn due_event(&self, now: i64) -> Option<&Meeting> {
        self.cache.calendar?;
        unique_due(self.meetings().iter().filter(|m| self.eligible(m, now)))
    }
    fn eligible(&self, m: &Meeting, now: i64) -> bool {
        self.hidden_key(m).is_none()
            && self.providers.contains_key(&m.id)
            && due_meeting(std::slice::from_ref(m), now).is_some()
    }
    fn key(&self, m: &Meeting, series: bool) -> Option<String> {
        use sha2::{Digest, Sha256};
        let id = if series { m.series_id.as_ref()? } else { &m.id };
        Some(hex::encode(Sha256::digest(format!(
            "{}-{series}-{id}",
            self.cache.calendar?.id
        ))))
    }
    fn hidden_key(&self, m: &Meeting) -> Option<String> {
        if self.cache.hidden.is_empty() {
            return None;
        }
        [true, false]
            .into_iter()
            .filter_map(|s| self.key(m, s))
            .find(|k| self.cache.hidden.contains(k))
    }
}

fn unique_due<'a>(mut candidates: impl Iterator<Item = &'a Meeting>) -> Option<&'a Meeting> {
    let one = candidates.next()?;
    candidates.next().is_none().then_some(one)
}
fn due_meeting(meetings: &[Meeting], now: i64) -> Option<&Meeting> {
    meetings
        .iter()
        .filter(|meeting| {
            if meeting.all_day || meeting.title.trim().is_empty() {
                return false;
            }
            match (event_instant(meeting, false), event_instant(meeting, true)) {
                (Some(start), Some(end)) => {
                    end > now && end > start && start <= now.saturating_add(600)
                }
                _ => false,
            }
        })
        .min_by_key(|meeting| {
            let start = event_instant(meeting, false).unwrap_or(i64::MAX);
            (start > now, start, &meeting.id)
        })
}

impl Agenda {
    pub fn new(cx: &mut Context<Reader>) -> Self {
        let path = preference_file().map(|p| p.with_file_name("google-agenda.json"));
        let (cache, message) = match path
            .as_deref()
            .map(|path| {
                let cache = Cache::load(path)?;
                if cache.legacy_oauth_data {
                    return Cache::update(path, |_| Ok(()));
                }
                Ok::<_, io::Error>(cache)
            })
            .transpose()
        {
            Ok(cache) => (cache.unwrap_or_default(), String::new()),
            Err(e) => (Cache::default(), e.to_string()),
        };
        let source_filter =
            cx.new(|cx| TextEntry::localized(cx.focus_handle(), "find-a-past-meeting"));
        cx.observe(&source_filter, |_, _, cx| cx.notify()).detach();
        Self {
            path,
            providers: providers(&cache),
            cache,
            selected: None,
            filter: Filter::Calls,
            undo: None,
            visible_count: 40,
            scroll: Default::default(),
            input: cx.new(|cx| TextEntry::password(cx.focus_handle(), "secret-ical-address")),
            feed_form: false,
            source_filter,
            source_list: vec![],
            series_follow_up: vec![],
            source_root: None,
            selected_sources: vec![],
            manual_context: false,
            choosing_sources: false,
            calendar_op: None,
            drive_op: None,
            prep_job: None,
            calendar_message: message,
            drive_message: String::new(),
            timer: None,
            backup_timer: None,
            calendar_locked: false,
            drive_locked: false,
            last_refresh_attempt: None,
            backups: vec![],
            upload: None,
        }
    }

    fn path(&self) -> io::Result<PathBuf> {
        self.path
            .clone()
            .ok_or_else(|| io::Error::other("Sonafolio’s settings directory is unavailable."))
    }
    fn connection(&self, scope: Scope) -> Option<Connection> {
        match scope {
            Scope::Calendar => self.cache.calendar,
            Scope::Drive => self.cache.drive,
            Scope::Profile | Scope::Documents => None,
        }
    }
    fn operation(&mut self, scope: Scope) -> &mut Option<Operation> {
        match scope {
            Scope::Calendar => &mut self.calendar_op,
            Scope::Drive => &mut self.drive_op,
            Scope::Profile | Scope::Documents => &mut self.drive_op,
        }
    }
    fn begin(&mut self, scope: Scope, label: &str) -> Option<Arc<AtomicBool>> {
        if self.operation(scope).is_some() {
            return None;
        }
        self.message(scope, String::new());
        let flag = Arc::new(AtomicBool::new(false));
        *self.operation(scope) = Some(Operation {
            flag: flag.clone(),
            label: label.into(),
            automatic_backup: false,
            disconnecting: false,
        });
        Some(flag)
    }
    fn begin_automatic_backup(&mut self, label: &str) -> Option<Arc<AtomicBool>> {
        if self.drive_op.is_some() {
            return None;
        }
        let flag = Arc::new(AtomicBool::new(false));
        self.drive_op = Some(Operation {
            flag: flag.clone(),
            label: label.into(),
            automatic_backup: true,
            disconnecting: false,
        });
        Some(flag)
    }
    fn finish(&mut self, scope: Scope, flag: &Arc<AtomicBool>) -> bool {
        if self
            .operation(scope)
            .as_ref()
            .is_some_and(|op| Arc::ptr_eq(&op.flag, flag))
        {
            self.operation(scope).take();
            true
        } else {
            false
        }
    }
    fn message(&mut self, scope: Scope, text: String) {
        match scope {
            Scope::Calendar => self.calendar_message = text,
            Scope::Drive => self.drive_message = text,
            Scope::Profile | Scope::Documents => self.calendar_message = text,
        }
    }
    fn meetings(&self) -> &[Meeting] {
        if self
            .cache
            .oauth_deadline
            .is_some_and(|deadline| deadline <= std::time::Instant::now())
        {
            return &[];
        }
        &self.cache.meetings
    }

    fn event(&self) -> Option<&Meeting> {
        self.meetings()
            .iter()
            .find(|m| Some(&m.id) == self.selected.as_ref() && self.hidden_key(m).is_none())
    }
    fn reconcile(&mut self, mut cache: Cache) {
        if cache.revision() < self.cache.revision() {
            return;
        }
        let changed = self.cache.calendar != cache.calendar;
        if changed {
            self.calendar_locked = false;
            self.undo = None;
            self.visible_count = 40;
            self.filter = Filter::Calls;
        }
        if !changed
            && cache.oauth_calendar()
            && cache.oauth_deadline.is_none()
            && self
                .cache
                .oauth_deadline
                .is_some_and(|t| t > std::time::Instant::now())
            && cache.calendar_scope_current
        {
            cache.meetings = std::mem::take(&mut self.cache.meetings);
            cache.briefs = std::mem::take(&mut self.cache.briefs);
            cache.refreshed = self.cache.refreshed;
            cache.oauth_deadline = self.cache.oauth_deadline;
        }
        if changed
            || self
                .selected
                .as_ref()
                .is_some_and(|id| !cache.meetings.iter().any(|m| &m.id == id))
        {
            self.selected = None;
            self.selected_sources.clear();
            self.choosing_sources = false;
            if let Some(job) = self.prep_job.take() {
                job.cancel();
            }
        }
        if self.cache.drive != cache.drive {
            self.drive_locked = false;
            self.backups.clear();
            if cache.drive.is_none() {
                self.backup_timer = None;
                if let Some(operation) = self
                    .drive_op
                    .as_ref()
                    .filter(|operation| operation.automatic_backup)
                {
                    operation.flag.store(true, Ordering::Release);
                }
            }
        }
        if !cache.automatic_drive_backups {
            self.backup_timer = None;
        }
        self.providers = providers(&cache);
        self.cache = cache;
    }
}

fn event_instant(meeting: &Meeting, end: bool) -> Option<i64> {
    let value = if end { &meeting.end } else { &meeting.start };
    if meeting.all_day {
        let date = NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .ok()?
            .and_time(chrono::NaiveTime::MIN);
        use chrono::TimeZone;
        if let Ok(zone) = meeting.time_zone.parse::<chrono_tz::Tz>() {
            zone.from_local_datetime(&date)
                .earliest()
                .map(|d| d.timestamp())
        } else {
            Local
                .from_local_datetime(&date)
                .earliest()
                .map(|d| d.timestamp())
        }
    } else {
        DateTime::parse_from_rfc3339(value)
            .ok()
            .map(|d| d.timestamp())
    }
}

fn event_time(meeting: &Meeting, locale: Language) -> String {
    if meeting.all_day {
        let inclusive = NaiveDate::parse_from_str(&meeting.end, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.pred_opt())
            .map(|d| d.to_string());
        let range = match inclusive {
            Some(last) if last > meeting.start => format!("{} – {last}", meeting.start),
            _ => meeting.start.clone(),
        };
        return locale.message("agenda-all-day", &[("range", range)]);
    }
    let Some(at) = event_instant(meeting, false).and_then(|n| DateTime::from_timestamp(n, 0))
    else {
        return meeting.start.clone();
    };
    let at = at.with_timezone(&Local);
    let date_time = |time: DateTime<Local>| {
        locale.message(
            "agenda-timed-date",
            &[
                ("year", time.format("%Y").to_string()),
                ("month", time.format("%m").to_string()),
                ("day", time.format("%d").to_string()),
                ("time", time.format("%H:%M").to_string()),
            ],
        )
    };
    let mut time = date_time(at);
    if let Some(end) = event_instant(meeting, true)
        .and_then(|n| DateTime::from_timestamp(n, 0))
        .map(|d| d.with_timezone(&Local))
        && end > at
    {
        let end = if end.date_naive() == at.date_naive() {
            end.format("%H:%M").to_string()
        } else {
            date_time(end)
        };
        time.push_str(&format!(" – {end}"));
    }
    time
}

impl Reader {
    pub(super) fn show_agenda(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() {
            return;
        }
        if self.settings_open {
            self.close_settings(cx);
        }
        self.playback = None;
        self.tools = Some(LibraryTools::Agenda);
        self.status.clear();
        if let Ok(cache) = self.agenda.path().and_then(|p| Cache::load(&p)) {
            self.agenda.reconcile(cache);
        }
        self.load_agenda_sources(cx);
        self.refresh_local_setup(cx);
        self.start_calendar_refreshes(cx);
        self.refresh_calendar_if_due(cx);
        cx.notify();
    }

    pub(super) fn start_calendar_refreshes(&mut self, cx: &mut Context<Self>) {
        if self.agenda.timer.is_some() || self.agenda.cache.calendar.is_none() {
            return;
        }
        self.refresh_calendar_if_due(cx);
        self.agenda.timer = Some(cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
                if reader
                    .update(cx, |reader, cx| reader.refresh_calendar_if_due(cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn refresh_calendar_if_due(&mut self, cx: &mut Context<Self>) {
        if self
            .agenda
            .cache
            .oauth_deadline
            .is_some_and(|deadline| deadline <= std::time::Instant::now())
        {
            self.agenda.cache.clear_agenda();
            self.agenda.providers.clear();
            if let Some(job) = self.agenda.prep_job.take() {
                job.cancel();
            }
            cx.notify();
        }
        if self.agenda.cache.oauth_calendar() && !self.agenda.cache.calendar_scope_current {
            return;
        }
        let now = Utc::now().timestamp_millis();
        if self.agenda.cache.calendar.is_some()
            && !self.agenda.calendar_locked
            && self.agenda.calendar_op.is_none()
            && self
                .agenda
                .cache
                .refreshed
                .is_none_or(|t| now.saturating_sub(t) >= 900_000)
            && self
                .agenda
                .last_refresh_attempt
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(300))
        {
            self.start_calendar_refresh(crate::credential_store::Interaction::Background, cx);
        }
    }

    pub(crate) fn cancel_google(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if let Some(op) = self.agenda.operation(scope).as_ref() {
            op.flag.store(true, Ordering::Release);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod due_tests {
    use super::*;

    fn meeting(id: &str, start: &str, end: &str) -> Meeting {
        Meeting {
            id: id.into(),
            title: id.into(),
            start: start.into(),
            end: end.into(),
            ..Default::default()
        }
    }

    #[test]
    fn concurrent_calls_require_an_explicit_selection() {
        let a = meeting("a", "2026-12-03T10:00:00Z", "2026-12-03T11:00:00Z");
        let b = meeting("b", &a.start, &a.end);
        assert!(unique_due([&a, &b].into_iter()).is_none());
        assert_eq!(unique_due([&b].into_iter()), Some(&b));
    }

    #[test]
    fn recognized_invitations_only() {
        let mut m = meeting("x", "", "");
        for url in [
            "https://meet.google.com/abc-defg-hij",
            "https://teams.microsoft.com/l/meetup-join/19%3ameeting_01/0?context=1",
            "https://us02web.zoom.us/j/123456789?pwd=test",
        ] {
            m.description = format!("Invitation (<a href=\"{url}\">Join</a>).");
            assert!(call_provider(&m).is_some(), "{url}");
        }
        m.description="Reminder https://zoom.us.example.net/j/123456789 https://example.com https://teams.microsoft.com/v2/".into();
        assert!(call_provider(&m).is_none());
        m.join_url = Some("https://zoom.us/j/123456789".into());
        assert!(call_provider(&m).is_some());
    }

    #[test]
    fn only_timed_current_or_imminent_named_events_are_candidates() {
        let now = DateTime::parse_from_rfc3339("2026-12-03T10:00:00Z")
            .unwrap()
            .timestamp();
        let mut all_day = meeting("all day", "2026-12-03", "2026-12-04");
        all_day.all_day = true;
        let events = vec![
            all_day,
            meeting("past", "2026-12-03T09:00:00Z", "2026-12-03T10:00:00Z"),
            meeting("tomorrow", "2026-12-04T10:00:00Z", "2026-12-04T11:00:00Z"),
            meeting("future", "2026-12-03T10:10:01Z", "2026-12-03T10:30:00Z"),
            meeting(
                "soon",
                "2026-12-03T11:10:00+01:00",
                "2026-12-03T11:30:00+01:00",
            ),
        ];
        assert_eq!(
            due_meeting(&events, now).map(|event| event.id.as_str()),
            Some("soon")
        );
        assert!(due_meeting(&events[..4], now).is_none());
    }

    #[test]
    fn active_meetings_precede_upcoming_and_invalid_entries() {
        let now = DateTime::parse_from_rfc3339("2026-12-03T10:00:00Z")
            .unwrap()
            .timestamp();
        let mut unnamed = meeting("untitled", "2026-12-03T09:00:00Z", "2026-12-03T11:00:00Z");
        unnamed.title.clear();
        let events = vec![
            unnamed,
            meeting("broken", "2026-12-03T09:00:00Z", "bad"),
            meeting("upcoming", "2026-12-03T10:01:00Z", "2026-12-03T11:00:00Z"),
            meeting("active", "2026-12-03T09:59:00Z", "2026-12-03T10:30:00Z"),
        ];
        assert_eq!(
            due_meeting(&events, now).map(|event| event.id.as_str()),
            Some("active")
        );
    }
}
