//! Local iCalendar event extraction for transcript-free meeting context notebooks.
pub mod feed;
use std::{io, str::FromStr};

use chrono::{DateTime, LocalResult, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::json;

use crate::{Notebook, transcript_import::import_note_context};

const MAX_FILE_BYTES: usize = 25 * 1024 * 1024;
const MAX_EVENTS: usize = 1_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalendarEvent {
    pub event_number: usize,
    pub uid: String,
    pub title: String,
    pub start_local: String,
    pub end_local: Option<String>,
    pub timezone: Option<String>,
    pub start_at_utc: Option<String>,
    pub end_at_utc: Option<String>,
    pub all_day: bool,
    pub participants: Vec<String>,
}

impl CalendarEvent {
    pub fn private_notes(&self) -> String {
        let mut notes = vec![format!("Meeting date: {}", self.start_local)];
        if let Some(end) = &self.end_local {
            notes.push(format!("End date: {end}"));
        }
        if let Some(timezone) = &self.timezone {
            notes.push(format!("Time zone: {timezone}"));
        }
        if !self.participants.is_empty() {
            notes.push(format!("Participants: {}", self.participants.join(", ")));
        }
        notes.join("\n")
    }
}

/// Parse local RFC 5545 calendar files. Floating local times remain floating;
/// TZID values must be recognized IANA zones and unambiguous at that date.
pub fn parse_ics(bytes: &[u8]) -> io::Result<Vec<CalendarEvent>> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(invalid("The calendar file exceeds the 25 MB import limit."));
    }
    let text =
        std::str::from_utf8(bytes).map_err(|_| invalid("The calendar file is not valid UTF-8."))?;
    let mut unfolded = Vec::<String>::new();
    for physical in text.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        if (physical.starts_with(' ') || physical.starts_with('\t')) && !unfolded.is_empty() {
            unfolded.last_mut().unwrap().push_str(&physical[1..]);
        } else if !physical.is_empty() {
            unfolded.push(physical.to_owned());
        }
    }
    let mut events = Vec::new();
    let mut current: Option<Vec<Property>> = None;
    for line in unfolded {
        if line.eq_ignore_ascii_case("BEGIN:VEVENT") {
            if current.is_some() {
                return Err(invalid("The calendar contains nested events."));
            }
            current = Some(Vec::new());
        } else if line.eq_ignore_ascii_case("END:VEVENT") {
            let Some(properties) = current.take() else {
                return Err(invalid("The calendar has an unmatched END:VEVENT."));
            };
            if let Some(event) = make_event(events.len() + 1, &properties)? {
                events.push(event);
                if events.len() > MAX_EVENTS {
                    return Err(invalid("The calendar contains more than 1,000 events."));
                }
            }
        } else if let Some(properties) = &mut current
            && let Some(property) = parse_property(&line)?
        {
            properties.push(property);
        }
    }
    if current.is_some() {
        return Err(invalid("The calendar contains an unfinished event."));
    }
    if events.is_empty() {
        return Err(invalid(
            "The calendar contains no importable meeting events.",
        ));
    }
    Ok(events)
}

pub fn import_calendar_event(
    library_root: &std::path::Path,
    source_name: &str,
    event: &CalendarEvent,
) -> io::Result<(std::path::PathBuf, Notebook)> {
    let provenance = json!({
        "sourceFormat": "iCalendar",
        "eventNumber": event.event_number,
        "eventUid": event.uid,
        "startLocal": event.start_local,
        "endLocal": event.end_local,
        "timezone": event.timezone,
        "participants": event.participants,
        "allDay": event.all_day
    });
    import_note_context(
        library_root,
        &event.title,
        source_name,
        &event.private_notes(),
        provenance,
        event.start_at_utc.as_deref(),
        event
            .end_at_utc
            .as_deref()
            .or(event.start_at_utc.as_deref()),
    )
}

#[derive(Clone, Debug)]
struct Property {
    name: String,
    params: Vec<(String, String)>,
    value: String,
}

fn parse_property(line: &str) -> io::Result<Option<Property>> {
    let mut quoted = false;
    let Some(colon) = line.char_indices().find_map(|(i, c)| {
        if c == '"' {
            quoted = !quoted;
        }
        (c == ':' && !quoted).then_some(i)
    }) else {
        return Ok(None);
    };
    let (head, value) = (&line[..colon], &line[colon + 1..]);
    let mut quoted = false;
    let mut segments = head.split(|c| {
        if c == '"' {
            quoted = !quoted;
        }
        c == ';' && !quoted
    });
    let name = segments.next().unwrap_or_default().to_ascii_uppercase();
    if name.is_empty() || name.len() > 80 {
        return Err(invalid("The calendar contains an invalid property name."));
    }
    let mut params = Vec::new();
    for segment in segments {
        let Some((key, value)) = segment.split_once('=') else {
            continue;
        };
        params.push((key.to_ascii_uppercase(), value.trim_matches('"').to_owned()));
    }
    Ok(Some(Property {
        name,
        params,
        value: unescape_text(value),
    }))
}

fn make_event(number: usize, properties: &[Property]) -> io::Result<Option<CalendarEvent>> {
    let first = |name: &str| properties.iter().find(|property| property.name == name);
    if first("STATUS").is_some_and(|property| property.value.eq_ignore_ascii_case("CANCELLED")) {
        return Ok(None);
    }
    let Some(title) = first("SUMMARY")
        .map(|property| property.value.trim())
        .filter(|title| !title.is_empty())
    else {
        return Ok(None);
    };
    if title.len() > 1_000 {
        return Err(invalid("The calendar event title exceeds 1,000 bytes."));
    }
    let Some(start_property) = first("DTSTART") else {
        return Ok(None);
    };
    let start = parse_datetime(start_property)?;
    let end_property = first("DTEND");
    let end = if let Some(property) = end_property {
        if !property.value.ends_with('Z')
            && start.timezone.is_some()
            && property.params.iter().all(|(key, _)| key != "TZID")
            && property.value.len() != 8
        {
            let mut property = property.clone();
            property
                .params
                .push(("TZID".into(), start.timezone.clone().unwrap()));
            Some(parse_datetime(&property)?)
        } else {
            Some(parse_datetime(property)?)
        }
    } else {
        None
    };
    if let (Some(start), Some(end)) = (&start.utc, end.as_ref().and_then(|date| date.utc.as_ref()))
    {
        let start = DateTime::parse_from_rfc3339(start)
            .map_err(|_| invalid("The calendar start date is invalid."))?;
        let end = DateTime::parse_from_rfc3339(end)
            .map_err(|_| invalid("The calendar end date is invalid."))?;
        if end < start {
            return Err(invalid("The calendar event ends before it starts."));
        }
    }
    let mut participants = Vec::new();
    for property in properties
        .iter()
        .filter(|property| matches!(property.name.as_str(), "ATTENDEE" | "ORGANIZER"))
    {
        let display_name = property
            .params
            .iter()
            .find(|(key, _)| key == "CN")
            .map(|(_, value)| unescape_text(value))
            .filter(|name| !name.trim().is_empty());
        let value = display_name.unwrap_or_else(|| {
            property
                .value
                .strip_prefix("mailto:")
                .unwrap_or(&property.value)
                .to_owned()
        });
        if !value.trim().is_empty()
            && !participants
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(&value))
        {
            participants.push(value);
        }
        if participants.len() > 1_000 {
            return Err(invalid(
                "A calendar event contains more than 1,000 participants.",
            ));
        }
    }
    let timezone = start
        .timezone
        .clone()
        .or_else(|| end.as_ref().and_then(|value| value.timezone.clone()));
    Ok(Some(CalendarEvent {
        event_number: number,
        uid: first("UID")
            .map(|property| property.value.clone())
            .unwrap_or_default(),
        title: title.to_owned(),
        start_local: start.display,
        end_local: end.as_ref().map(|value| value.display.clone()),
        timezone,
        start_at_utc: start.utc,
        end_at_utc: end.and_then(|value| value.utc),
        all_day: start.all_day,
        participants,
    }))
}

struct ParsedDate {
    display: String,
    timezone: Option<String>,
    utc: Option<String>,
    all_day: bool,
}

fn parse_datetime(property: &Property) -> io::Result<ParsedDate> {
    let value = property.value.trim();
    if value.len() == 8 && value.bytes().all(|byte| byte.is_ascii_digit()) {
        let date = NaiveDate::parse_from_str(value, "%Y%m%d")
            .map_err(|_| invalid("The calendar contains an invalid all-day date."))?;
        return Ok(ParsedDate {
            display: format!("{} (all day)", date.format("%Y-%m-%d")),
            timezone: None,
            utc: None,
            all_day: true,
        });
    }
    let timezone = property
        .params
        .iter()
        .find(|(key, _)| key == "TZID")
        .map(|(_, value)| value.clone());
    if let Some(value) = value.strip_suffix('Z') {
        let date = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S")
            .map_err(|_| invalid("The calendar contains an invalid UTC date."))?
            .and_utc();
        return Ok(ParsedDate {
            display: date.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
            timezone: Some("UTC".into()),
            utc: Some(date.to_rfc3339()),
            all_day: false,
        });
    }
    let local = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S")
        .map_err(|_| invalid("The calendar contains an invalid local date."))?;
    if let Some(zone_name) = timezone {
        let zone = Tz::from_str(&zone_name).map_err(|_| invalid("This calendar uses an unsupported TZID; use an IANA time zone such as Europe/Paris."))?;
        let date = match zone.from_local_datetime(&local) {
            LocalResult::Single(value) => value.with_timezone(&Utc),
            LocalResult::Ambiguous(_, _) => {
                return Err(invalid(
                    "This calendar event falls in an ambiguous daylight-saving transition.",
                ));
            }
            LocalResult::None => {
                return Err(invalid(
                    "This calendar event falls in a nonexistent daylight-saving time.",
                ));
            }
        };
        Ok(ParsedDate {
            display: format!("{} ({zone_name})", local.format("%Y-%m-%d %H:%M:%S")),
            timezone: Some(zone_name),
            utc: Some(date.to_rfc3339()),
            all_day: false,
        })
    } else {
        Ok(ParsedDate {
            display: format!(
                "{} (floating local time)",
                local.format("%Y-%m-%d %H:%M:%S")
            ),
            timezone: None,
            utc: None,
            all_day: false,
        })
    }
}

fn unescape_text(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n' | 'N') => output.push('\n'),
                Some(next) => output.push(next),
                None => output.push('\\'),
            }
        } else {
            output.push(ch);
        }
    }
    output
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn unfolds_event_and_converts_tzid_through_dst_correctly() {
        let ics = b"BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:one\r\nSUMMARY:Q1 planning\r\nDTSTART;TZID=America/New_York:20260310T090000\r\nDTEND;TZID=America/New_York:20260310T100000\r\nATTENDEE;CN=Alex Smith:mailto:alex@example.com\r\nDESCRIPTION:private\\nnotes must not be imported\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let events = parse_ics(ics).unwrap();
        assert_eq!(
            events[0].start_at_utc.as_deref(),
            Some("2026-03-10T13:00:00+00:00")
        );
        assert_eq!(events[0].participants, ["Alex Smith"]);
        assert!(!events[0].private_notes().contains("private"));
    }

    #[test]
    fn keeps_all_day_and_floating_local_dates_without_guessing_utc() {
        let ics = b"BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:All day\nDTSTART;VALUE=DATE:20260604\nEND:VEVENT\nBEGIN:VEVENT\nSUMMARY:Floating\nDTSTART:20260604T090000\nEND:VEVENT\nEND:VCALENDAR\n";
        let events = parse_ics(ics).unwrap();
        assert!(events[0].all_day);
        assert!(events[0].start_at_utc.is_none());
        assert!(events[1].start_at_utc.is_none());
        assert!(events[1].start_local.contains("floating local time"));
    }

    #[test]
    fn rejects_unknown_zone_bad_dates_and_empty_files() {
        let bad_zone = b"BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:Test\nDTSTART;TZID=Custom/Unknown:20260101T100000\nEND:VEVENT\nEND:VCALENDAR\n";
        assert!(parse_ics(bad_zone).is_err());
        let bad_date = b"BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:Test\nDTSTART:20260230T100000Z\nEND:VEVENT\nEND:VCALENDAR\n";
        assert!(parse_ics(bad_date).is_err());
        assert!(parse_ics(b"BEGIN:VCALENDAR\nEND:VCALENDAR\n").is_err());
    }

    #[test]
    fn event_import_creates_private_note_only_notebook_without_media() {
        let ics = b"BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:one\nSUMMARY:Q1 planning\nDTSTART;TZID=Europe/Paris:20260310T090000\nATTENDEE;CN=Alex Smith:mailto:alex@example.com\nEND:VEVENT\nEND:VCALENDAR\n";
        let event = parse_ics(ics).unwrap().remove(0);
        let temp = tempfile::tempdir().unwrap();
        let (path, book) = import_calendar_event(temp.path(), "meetings.ics", &event).unwrap();
        assert_eq!(book.title, "Q1 planning");
        assert!(book.transcript.is_empty());
        assert!(book.audio.is_empty());
        assert!(book.notes.contains("Europe/Paris"));
        assert!(book.notes.contains("Alex Smith"));
        assert_eq!(
            book.started_at_utc.as_deref(),
            Some("2026-03-10T08:00:00+00:00")
        );
        assert!(!path.join("notebook/imported-source.ics").exists());
        assert!(Path::new(&path).join("notebook/notebook.json").is_file());
    }
}
