//! A bounded rolling window of a Google iCal subscription. Recurrence keys refer
//! to the original instance, including when a single occurrence has been moved.
use super::{Property, invalid, parse_property};
use chrono::{DateTime, Days, NaiveDate, NaiveDateTime, Offset, TimeDelta, TimeZone, Utc};
use rrule::{RRule, RRuleSet, Tz, Unvalidated};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meeting {
    pub id: String,
    pub title: String,
    /// RFC 3339 for timed events and YYYY-MM-DD for all-day events.
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub time_zone: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_url: Option<String>,
    pub attendees: Vec<String>,
    /// Opaque stable identity shared by occurrences of a recurring event.
    /// Provider identifiers are hashed before persistence to avoid retaining raw calendar IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_id: Option<String>,
}

const MAX_COMPONENTS: usize = 50_000;
pub const MAX_OCCURRENCES: usize = 2_000;

#[derive(Default)]
pub struct FeedWindow {
    pub meetings: Vec<Meeting>,
    /// Individual entries whose time or recurrence could not be interpreted.
    pub skipped: usize,
}

struct Component(Vec<Property>);

impl Component {
    fn get(&self, name: &str) -> Option<&Property> {
        self.0.iter().find(|p| p.name == name)
    }

    fn text(&self, name: &str) -> &str {
        self.get(name).map_or("", |v| v.value.trim())
    }

    fn cancelled(&self) -> bool {
        self.text("STATUS").eq_ignore_ascii_case("CANCELLED")
    }
}

fn param<'a>(p: &'a Property, key: &str) -> Option<&'a str> {
    p.params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn time_zone(name: &str) -> io::Result<Tz> {
    let zone = name.parse::<chrono_tz::Tz>().ok().or_else(|| {
        name.parse::<windows_timezones::WindowsTimezone>()
            .ok()
            .map(Into::into)
    });
    zone.map(Tz::Tz)
        .ok_or_else(|| invalid("Unsupported calendar timezone."))
}

fn date(p: &Property, value: &str, default_zone: Tz) -> io::Result<DateTime<Tz>> {
    let zone = if value.ends_with('Z') {
        Tz::UTC
    } else if let Some(zone) = param(p, "TZID") {
        time_zone(zone)?
    } else {
        default_zone
    };
    let value = value.trim_end_matches('Z');
    let naive = if value.len() == 8 {
        NaiveDate::parse_from_str(value, "%Y%m%d").map(|n| n.and_time(chrono::NaiveTime::MIN))
    } else {
        NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S")
    }
    .map_err(|_| invalid("Invalid iCalendar date."))?;
    if let Some(at) = zone.from_local_datetime(&naive).earliest() {
        return Ok(at);
    }
    // RFC 5545 applies the UTC offset before the gap to a nonexistent local time.
    // Real transitions include half hours and, historically, whole skipped days.
    for hours in [1, 2, 4, 8, 24, 48] {
        if let Some(before) = naive
            .checked_sub_signed(TimeDelta::hours(hours))
            .and_then(|time| zone.from_local_datetime(&time).earliest())
            && let Some(utc) = naive.checked_sub_offset(before.offset().fix())
        {
            return Ok(zone.from_utc_datetime(&utc));
        }
    }
    Err(invalid("Invalid local time in calendar."))
}

fn components(bytes: &[u8]) -> io::Result<(Vec<Component>, Tz)> {
    if bytes.len() > super::MAX_FILE_BYTES {
        return Err(invalid("The calendar feed exceeds 25 MiB."));
    }
    let input =
        std::str::from_utf8(bytes).map_err(|_| invalid("The calendar feed is not valid UTF-8."))?;
    let mut list = Vec::new();
    let mut fields = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut closed = false;
    let mut zone = Tz::LOCAL;
    let mut line = String::new();
    let mut consume = |line: &str| -> io::Result<()> {
        if line.is_empty() {
            return Ok(());
        }
        let Some(p) = parse_property(line)? else {
            return Ok(());
        };
        match p.name.as_str() {
            "BEGIN" => {
                if closed || stack.len() >= 16 || (stack.is_empty() && p.value != "VCALENDAR") {
                    return Err(invalid("Invalid calendar component."));
                }
                stack.push(p.value);
            }
            "END" => {
                if stack.pop().as_deref() != Some(p.value.as_str()) {
                    return Err(invalid("Incomplete calendar component."));
                }
                if p.value == "VEVENT" && stack.len() == 1 {
                    if list.len() >= MAX_COMPONENTS {
                        return Err(invalid("The calendar has too many events."));
                    }
                    list.push(Component(std::mem::take(&mut fields)));
                }
                if p.value == "VCALENDAR" {
                    closed = true;
                }
            }
            "X-WR-TIMEZONE" if stack.len() == 1 => {
                zone = time_zone(&p.value)?;
            }
            _ if stack.len() == 2 && stack[1] == "VEVENT" => {
                if fields.len() >= 4096 {
                    return Err(invalid("One calendar event is too large."));
                }
                fields.push(p);
            }
            _ => {}
        }
        Ok(())
    };
    for physical in input.trim_start_matches('\u{feff}').lines() {
        if let Some(rest) = physical.strip_prefix([' ', '\t']) {
            line.push_str(rest);
        } else {
            consume(&line)?;
            line.clear();
            line.push_str(physical);
        }
        if line.len() > 1024 * 1024 {
            return Err(invalid("A calendar property is too large."));
        }
    }
    consume(&line)?;
    if !closed || !stack.is_empty() {
        return Err(invalid("The calendar download is incomplete."));
    }
    Ok((list, zone))
}

fn declined(event: &Component, account: Option<&str>) -> bool {
    account.is_some_and(|account| {
        event.0.iter().any(|p| {
            p.name == "ATTENDEE"
                && p.value
                    .get(7..)
                    .is_some_and(|v| v.eq_ignore_ascii_case(account))
                && p.value
                    .get(..7)
                    .is_some_and(|v| v.eq_ignore_ascii_case("mailto:"))
                && param(p, "PARTSTAT").is_some_and(|v| v.eq_ignore_ascii_case("DECLINED"))
        })
    })
}

fn starts(
    event: &Component,
    start: DateTime<Tz>,
    from: DateTime<Tz>,
    to: DateTime<Tz>,
    work: &mut usize,
) -> io::Result<Vec<DateTime<Tz>>> {
    let mut set = RRuleSet::new(start).rdate(start);
    for p in &event.0 {
        match p.name.as_str() {
            "RRULE" => {
                if p.value.len() > 1024 || p.value.split(',').count() > 64 {
                    return Err(invalid("The calendar recurrence is too complex."));
                }
                let rule = p
                    .value
                    .parse::<RRule<Unvalidated>>()
                    .and_then(|r| r.validate(start))
                    .map_err(|_| invalid("Invalid calendar recurrence."))?;
                let times_per_day = rule.get_by_hour().len().max(1)
                    * rule.get_by_minute().len().max(1)
                    * rule.get_by_second().len().max(1);
                if times_per_day > 128 {
                    return Err(invalid(
                        "The calendar recurrence has too many time combinations.",
                    ));
                }
                set = set.rrule(rule);
            }
            "RDATE" | "EXDATE" => {
                for value in p.value.split(',') {
                    let at = date(p, value, start.timezone())?;
                    set = if p.name == "RDATE" {
                        set.rdate(at)
                    } else {
                        set.exdate(at)
                    };
                }
            }
            _ => {}
        }
    }
    // Applying after() inside the iterator allows unlimited traversal of historical
    // occurrences before the first matching date. Bound that work as well as output.
    let limit = (*work).min(32_000);
    let result = set.before(to).all((limit + 1) as u16);
    *work -= result.dates.len().min(limit);
    if result.limited || result.dates.len() > limit {
        return Err(invalid(
            "The calendar recurrence exceeds the expansion limit.",
        ));
    }
    Ok(result.dates.into_iter().filter(|v| *v >= from).collect())
}

#[derive(Clone, Copy)]
struct EventLength {
    days: u64,
    seconds: TimeDelta,
}
impl EventLength {
    fn read(event: &Component, start: DateTime<Tz>, all_day: bool) -> io::Result<Self> {
        let mut length = Self {
            days: u64::from(all_day),
            seconds: TimeDelta::zero(),
        };
        if let Some(end) = event.get("DTEND") {
            let end = date(end, &end.value, start.timezone())?;
            if end < start {
                return Err(invalid("Event ends before its start."));
            }
            if all_day {
                length.days = (end.date_naive() - start.date_naive()).num_days() as u64;
            } else {
                length.seconds = end - start;
            }
        } else if let Some(p) = event.get("DURATION") {
            static DURATION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(r"^\+?P(?:(\d{1,6})W|(?:(\d{1,6})D)?(?:T(?:(\d{1,6})H)?(?:(\d{1,6})M)?(?:(\d{1,6})S)?)?)$").unwrap()
            });
            let caps = DURATION
                .captures(&p.value)
                .filter(|c| c.iter().skip(1).any(|s| s.is_some()))
                .ok_or_else(|| invalid("Invalid calendar duration."))?;
            let n = |i: usize| {
                caps.get(i)
                    .and_then(|s| s.as_str().parse::<i64>().ok())
                    .unwrap_or(0)
            };
            length.days = (n(1) * 7 + n(2)) as u64;
            length.seconds = TimeDelta::seconds(n(3) * 3600 + n(4) * 60 + n(5));
            if all_day && length.seconds != TimeDelta::zero() {
                return Err(invalid("Invalid all-day event duration."));
            }
        }
        Ok(length)
    }
    fn end(self, at: DateTime<Tz>) -> io::Result<DateTime<Tz>> {
        at.checked_add_days(Days::new(self.days))
            .and_then(|d| d.checked_add_signed(self.seconds))
            .ok_or_else(|| invalid("Invalid calendar end date."))
    }
}

struct Occurrence {
    at: DateTime<Tz>,
    until: DateTime<Tz>,
    all_day: bool,
}

fn occurrences(
    event: &Component,
    zone: Tz,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    master: bool,
    work: &mut usize,
) -> io::Result<Vec<Occurrence>> {
    let p = event
        .get("DTSTART")
        .ok_or_else(|| invalid("Missing calendar start time."))?;
    let start = date(p, &p.value, zone)?;
    let all_day = p.value.len() == 8;
    let length = EventLength::read(event, start, all_day)?;
    let mut result = Vec::new();
    let duration = length.end(start)? - start;
    let dates = if master
        && event
            .0
            .iter()
            .any(|p| matches!(p.name.as_str(), "RRULE" | "RDATE" | "EXDATE"))
    {
        let earliest = from
            .checked_sub_signed(duration + TimeDelta::days(1))
            .ok_or_else(|| invalid("Invalid calendar range."))?;
        starts(
            event,
            start,
            earliest.with_timezone(&start.timezone()),
            to.with_timezone(&start.timezone()),
            work,
        )?
    } else {
        vec![start]
    };
    for at in dates {
        let until = length.end(at)?;
        if at < to && (until > from || at >= from) {
            result.push(Occurrence { at, until, all_day });
            if result.len() > MAX_OCCURRENCES {
                return Err(invalid("Too many occurrences in a meeting series."));
            }
        }
    }
    Ok(result)
}

/// Read a complete time window. An incomplete download or exhausted global limit
/// returns an error so the caller can keep its previous offline agenda. Isolated
/// entries with unsupported dates are counted alongside the readable meetings.
pub fn window(
    bytes: &[u8],
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    account: Option<&str>,
    cancel: &AtomicBool,
) -> io::Result<FeedWindow> {
    if to <= from || to - from > TimeDelta::days(32) {
        return Err(invalid("Invalid agenda window."));
    }
    let (events, zone) = components(bytes)?;
    let mut by_key = BTreeMap::new();
    let mut skipped = 0;
    let event_count = events.len();
    for event in events {
        let uid = event.text("UID");
        if uid.is_empty() || uid.len() > 2048 {
            skipped += 1;
            continue;
        }
        let Ok(original) = event
            .get("RECURRENCE-ID")
            .map(|p| date(p, &p.value, zone).map(|d| d.timestamp()))
            .transpose()
        else {
            skipped += 1;
            continue;
        };
        let key = (uid.to_owned(), original);
        // More than one revision can occur in an export. SEQUENCE precedes DTSTAMP.
        let revision = (
            event.text("SEQUENCE").parse::<u32>().unwrap_or(0),
            event.text("DTSTAMP").to_owned(),
        );
        if by_key
            .get(&key)
            .is_none_or(|(current, _)| current <= &revision)
        {
            by_key.insert(key, (revision, event));
        }
    }
    let mut output = BTreeMap::new();
    let mut work = 200_000;
    for ((uid, original), (_, event)) in &by_key {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Calendar refresh cancelled.",
            ));
        }
        if event.cancelled() || declined(event, account) {
            continue;
        }
        let master = original.and_then(|_| by_key.get(&(uid.clone(), None)).map(|(_, m)| m));
        if master.is_some_and(|m| {
            m.cancelled() || (event.get("ATTENDEE").is_none() && declined(m, account))
        }) {
            continue;
        }
        let instances = occurrences(event, zone, from, to, original.is_none(), &mut work);
        if work == 0 {
            return Err(invalid(
                "The calendar exceeds the total recurrence expansion limit.",
            ));
        }
        let Ok(instances) = instances else {
            skipped += 1;
            continue;
        };
        for Occurrence { at, until, all_day } in instances {
            if original.is_none() && by_key.contains_key(&(uid.clone(), Some(at.timestamp()))) {
                continue;
            }
            let stamp = |v: DateTime<Tz>| {
                if all_day {
                    v.date_naive().to_string()
                } else {
                    v.to_rfc3339()
                }
            };
            let key = match original {
                Some(id) => format!("{uid}\0{id}"),
                None if event
                    .0
                    .iter()
                    .any(|p| matches!(p.name.as_str(), "RRULE" | "RDATE")) =>
                {
                    format!("{uid}\0{}", at.timestamp())
                }
                None => uid.clone(),
            };
            let id = hex::encode(Sha256::digest(key));
            let recurring = original.is_some()
                || event
                    .0
                    .iter()
                    .any(|p| matches!(p.name.as_str(), "RRULE" | "RDATE"));
            let series_id = recurring.then(|| hex::encode(Sha256::digest(format!("ical\0{uid}"))));
            let mut seen = BTreeSet::new();
            let participants =
                if event.get("ATTENDEE").is_none() && event.get("ORGANIZER").is_none() {
                    master.unwrap_or(event)
                } else {
                    event
                };
            let attendees = participants
                .0
                .iter()
                .filter(|p| matches!(p.name.as_str(), "ATTENDEE" | "ORGANIZER"))
                .filter_map(|p| {
                    param(p, "CN")
                        .filter(|n| !n.is_empty())
                        .or_else(|| p.value.strip_prefix("mailto:"))
                })
                .filter(|s| seen.insert(s.to_lowercase()))
                .take(100)
                .map(|s| s.chars().take(200).collect())
                .collect();
            let field = |key| {
                event
                    .get(key)
                    .or_else(|| master.and_then(|m| m.get(key)))
                    .map_or("", |p| p.value.trim())
            };
            output.insert(
                id.clone(),
                (
                    at.timestamp(),
                    Meeting {
                        id,
                        title: field("SUMMARY").chars().take(500).collect(),
                        start: stamp(at),
                        end: stamp(until),
                        all_day,
                        time_zone: at.timezone().name().into(),
                        description: field("DESCRIPTION").chars().take(4000).collect(),
                        join_url: ["CONFERENCE", "X-GOOGLE-CONFERENCE", "URL", "LOCATION"]
                            .into_iter()
                            .map(field)
                            .find(|s| s.contains("https://") && s.len() <= 4096)
                            .map(|s| s.to_owned()),
                        attendees,
                        series_id,
                    },
                ),
            );
            if output.len() > MAX_OCCURRENCES {
                return Err(invalid("Too many upcoming meetings."));
            }
        }
    }
    if skipped > 0 && skipped == event_count {
        return Err(invalid("The events in this calendar could not be read."));
    }
    let mut entries: Vec<_> = output.into_values().collect();
    entries.sort_by(|(a, am), (b, bm)| a.cmp(b).then_with(|| am.id.cmp(&bm.id)));
    Ok(FeedWindow {
        meetings: entries.into_iter().map(|(_, meeting)| meeting).collect(),
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(body: &str, start: &str, end: &str) -> io::Result<Vec<Meeting>> {
        let feed = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nX-WR-TIMEZONE:Europe/Paris\r\n{body}END:VCALENDAR\r\n"
        );
        window(
            feed.as_bytes(),
            start.parse().unwrap(),
            end.parse().unwrap(),
            Some("person@example.test"),
            &AtomicBool::new(false),
        )
        .map(|w| w.meetings)
    }

    #[test]
    fn expanded_series_honors_exclusions_moved_instances_and_cancellation_across_dst() {
        let body = concat!(
            "BEGIN:VEVENT\nUID:atlas\nDTSTART;TZID=Europe/Paris:20260323T090000\nDTEND;TZID=Europe/Paris:20260323T100000\nSUMMARY:Atlas\nRRULE:FREQ=WEEKLY;COUNT=4\nEXDATE;TZID=Europe/Paris:20260406T090000\nEND:VEVENT\n",
            "BEGIN:VEVENT\nUID:atlas\nRECURRENCE-ID;TZID=Europe/Paris:20260330T090000\nDTSTART;TZID=Europe/Paris:20260331T103000\nDTEND;TZID=Europe/Paris:20260331T113000\nSUMMARY:Atlas moved\nATTENDEE;CN=\"Lou: Product; Europe\":mailto:lou@example.test\nEND:VEVENT\n",
            "BEGIN:VEVENT\nUID:atlas\nRECURRENCE-ID;TZID=Europe/Paris:20260413T090000\nSTATUS:CANCELLED\nEND:VEVENT\n"
        );
        let meetings = parse(body, "2026-03-20T00:00:00Z", "2026-04-15T00:00:00Z").unwrap();
        assert_eq!(meetings.len(), 2);
        assert!(meetings[0].start.starts_with("2026-03-23T09:00:00+01:00"));
        assert!(meetings[1].start.starts_with("2026-03-31T10:30:00+02:00"));
        assert_eq!(meetings[1].attendees, ["Lou: Product; Europe"]);
        assert!(meetings[0].series_id.is_some());
        assert_eq!(meetings[0].series_id, meetings[1].series_id);
        let before = parse(
            body.split("BEGIN:VEVENT\nUID:atlas\nRECURRENCE-ID")
                .next()
                .unwrap(),
            "2026-03-20T00:00:00Z",
            "2026-04-15T00:00:00Z",
        )
        .unwrap();
        assert_eq!(meetings[1].id, before[1].id);
        assert_eq!(meetings[0].series_id, before[0].series_id);
    }

    #[test]
    fn standalone_events_have_no_series_identity() {
        let meetings = parse(
            "BEGIN:VEVENT\nUID:one-off\nDTSTART:20260323T090000Z\nDTEND:20260323T100000Z\nSUMMARY:One off\nEND:VEVENT\n",
            "2026-03-20T00:00:00Z",
            "2026-03-25T00:00:00Z",
        )
        .unwrap();
        assert_eq!(meetings.len(), 1);
        assert_eq!(meetings[0].series_id, None);
    }

    #[test]
    fn all_day_intervals_and_self_declines_filter_correctly() {
        let body = concat!(
            "BEGIN:VEVENT\nUID:days\nSUMMARY:Retreat\nDTSTART;VALUE=DATE:20260328\nDTEND;VALUE=DATE:20260330\nEND:VEVENT\n",
            "BEGIN:VEVENT\nUID:declined\nSUMMARY:Other meeting\nDTSTART:20260329T120000Z\nATTENDEE;PARTSTAT=DECLINED:mailto:person@example.test\nEND:VEVENT\n"
        );
        let meetings = parse(body, "2026-03-29T00:00:00Z", "2026-03-30T00:00:00Z").unwrap();
        assert_eq!(meetings.len(), 1);
        assert!(meetings[0].all_day);
        assert_eq!(meetings[0].end, "2026-03-30");
        assert!(
            parse(body, "2026-03-30T00:00:00Z", "2026-03-31T00:00:00Z")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn windows_zones_and_nominal_calendar_days_preserve_wall_time_across_dst() {
        let body = concat!(
            "BEGIN:VEVENT\nUID:day\nSUMMARY:Day\nDTSTART;TZID=Romance Standard Time:20260328T090000\nDURATION:P1D\nEND:VEVENT\n",
            "BEGIN:VEVENT\nUID:hours\nSUMMARY:Hours\nDTSTART;TZID=Europe/Paris:20260328T090000\nDURATION:PT24H\nEND:VEVENT\n",
            "BEGIN:VEVENT\nUID:gap\nSUMMARY:Gap\nDTSTART;TZID=Europe/Paris:20260329T023000\nEND:VEVENT\n"
        );
        let meetings = parse(body, "2026-03-28T00:00:00Z", "2026-03-30T00:00:00Z").unwrap();
        let find = |title| meetings.iter().find(|m| m.title == title).unwrap();
        assert_eq!(find("Day").end, "2026-03-29T09:00:00+02:00");
        assert_eq!(find("Hours").end, "2026-03-29T10:00:00+02:00");
        assert_eq!(find("Gap").start, "2026-03-29T03:30:00+02:00");
    }

    #[test]
    fn isolated_invalid_events_do_not_hide_readable_meetings() {
        let calendar=b"BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:broken\nDTSTART;TZID=unknown:20180210T090000\nEND:VEVENT\nBEGIN:VEVENT\nUID:weekly\nDTSTART:20260326T090000Z\nRDATE:20260328T090000Z\nSUMMARY:Budget\nEND:VEVENT\nEND:VCALENDAR\n";
        let result = window(
            calendar,
            "2026-03-25T00:00:00Z".parse().unwrap(),
            "2026-03-30T00:00:00Z".parse().unwrap(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(result.skipped, 1);
        assert_eq!(result.meetings.len(), 2);
        assert!(result.meetings.iter().all(|m| m.title == "Budget"));
        assert_ne!(result.meetings[0].id, result.meetings[1].id);
    }

    #[test]
    fn empty_calendars_replace_the_window_and_incomplete_feeds_cannot_clear_it() {
        let start = "2026-12-01T00:00:00Z";
        let end = "2026-12-14T00:00:00Z";
        assert!(parse("", start, end).unwrap().is_empty());
        assert!(parse("BEGIN:VEVENT\n", start, end).is_err());
        assert!(
            window(
                b"<html>not a calendar</html>",
                start.parse().unwrap(),
                end.parse().unwrap(),
                None,
                &AtomicBool::new(false)
            )
            .is_err()
        );
    }
}
