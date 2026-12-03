mod access;
mod drive;
mod prep;
mod store;
mod view;

use super::{
    Reader, appearance::language, assistant_queue::JobHandle, library_tools::LibraryTools,
    preferences::preference_file, text_entry::TextEntry,
};
use chrono::{DateTime, Local, NaiveDate, Utc};
use gpui::{AppContext, Context, Entity, Task};
use localscribe_google::{DriveBackup, Scope};
use localscribe_notebook::{NotebookListing, calendar_import::feed::Meeting};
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
}
impl Drop for Operation {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Release);
    }
}

pub(super) struct Agenda {
    path: Option<PathBuf>,
    cache: Cache,
    selected: Option<String>,
    page: usize,
    input: Entity<TextEntry>,
    source_filter: Entity<TextEntry>,
    feed_form: bool,
    source_list: Vec<NotebookListing>,
    source_root: Option<PathBuf>,
    selected_sources: Vec<String>,
    choosing_sources: bool,
    calendar_op: Option<Operation>,
    drive_op: Option<Operation>,
    prep_job: Option<JobHandle>,
    calendar_message: String,
    drive_message: String,
    timer: Option<Task<()>>,
    last_refresh_attempt: Option<std::time::Instant>,
    backups: Vec<DriveBackup>,
    upload: Option<(PathBuf, String)>,
}

impl Agenda {
    pub(super) fn drive_busy(&self) -> bool {
        self.drive_op.is_some()
    }

    pub fn new(cx: &mut Context<Reader>) -> Self {
        let path = preference_file().map(|p| p.with_file_name("google-agenda.json"));
        let (cache, message) = match path.as_deref().map(Cache::load).transpose() {
            Ok(cache) => (cache.unwrap_or_default(), String::new()),
            Err(e) => (Cache::default(), e.to_string()),
        };
        let source_filter = cx.new(|cx| {
            TextEntry::localized(
                cx.focus_handle(),
                "Find a past meeting",
                "Rechercher une réunion passée",
            )
        });
        cx.observe(&source_filter, |_, _, cx| cx.notify()).detach();
        Self {
            path,
            cache,
            selected: None,
            page: 0,
            input: cx.new(|cx| {
                TextEntry::password(
                    cx.focus_handle(),
                    "Secret iCal address",
                    "Adresse iCal secrète",
                )
            }),
            feed_form: false,
            source_filter,
            source_list: vec![],
            source_root: None,
            selected_sources: vec![],
            choosing_sources: false,
            calendar_op: None,
            drive_op: None,
            prep_job: None,
            calendar_message: message,
            drive_message: String::new(),
            timer: None,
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
        }
    }
    fn operation(&mut self, scope: Scope) -> &mut Option<Operation> {
        match scope {
            Scope::Calendar => &mut self.calendar_op,
            Scope::Drive => &mut self.drive_op,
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
        }
    }
    fn event(&self) -> Option<&Meeting> {
        self.cache
            .meetings
            .iter()
            .find(|m| Some(&m.id) == self.selected.as_ref())
    }
    fn reconcile(&mut self, cache: Cache) {
        if cache.revision() < self.cache.revision() {
            return;
        }
        let changed = self.cache.calendar != cache.calendar;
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
            self.backups.clear();
        }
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

fn event_time(meeting: &Meeting, french: bool) -> String {
    if meeting.all_day {
        let inclusive = NaiveDate::parse_from_str(&meeting.end, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.pred_opt())
            .map(|d| d.to_string());
        let range = match inclusive {
            Some(last) if last > meeting.start => format!("{} – {last}", meeting.start),
            _ => meeting.start.clone(),
        };
        return format!(
            "{range} · {}",
            if french {
                "Toute la journée"
            } else {
                "All day"
            }
        );
    }
    let Some(at) = event_instant(meeting, false).and_then(|n| DateTime::from_timestamp(n, 0))
    else {
        return meeting.start.clone();
    };
    let at = at.with_timezone(&Local);
    let format = if french {
        "%d/%m/%Y · %H:%M"
    } else {
        "%Y-%m-%d · %H:%M"
    };
    let mut time = at.format(format).to_string();
    if let Some(end) = event_instant(meeting, true)
        .and_then(|n| DateTime::from_timestamp(n, 0))
        .map(|d| d.with_timezone(&Local))
        && end > at
    {
        let end_format = if end.date_naive() == at.date_naive() {
            "%H:%M"
        } else {
            format
        };
        time.push_str(&format!(" – {}", end.format(end_format)));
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
        let now = Utc::now().timestamp_millis();
        if self.agenda.cache.calendar.is_some()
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
            self.refresh_calendar(cx);
        }
    }

    fn cancel_google(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if let Some(op) = self.agenda.operation(scope).as_ref() {
            op.flag.store(true, Ordering::Release);
        }
        cx.notify();
    }
}
