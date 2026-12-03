use super::{AudioSetup, Reader, TextEntry};
use crate::appearance::Language;
use chrono::{DateTime, FixedOffset, Local, LocalResult, NaiveDateTime, TimeZone};
use gpui::{Context, Entity, prelude::*};
use localscribe_recorder::{ImportDate, suggested_import_time};
use std::path::PathBuf;

const DATE_FORMAT: &str = "%Y-%m-%d %H:%M";

pub(super) struct ImportDetails {
    pub date: Entity<TextEntry>,
    suggestion: Option<(String, ImportDate)>,
}

pub(super) enum InvalidDate {
    Format,
    Ambiguous,
    MissingHour,
}

impl InvalidDate {
    pub fn message(&self, locale: Language) -> &'static str {
        match self {
            Self::Format => locale.pick(
                "Enter the recorded date as YYYY-MM-DD HH:MM or as an ISO timestamp with an offset.",
                "Saisissez la date au format AAAA-MM-JJ HH:MM ou au format ISO avec un décalage horaire.",
            ),
            Self::Ambiguous => locale.pick(
                "This local time occurs twice. Enter an ISO timestamp with the intended offset, such as 2026-10-25T02:30:00+02:00.",
                "Cette heure locale existe deux fois. Saisissez une date ISO avec le décalage voulu, par exemple 2026-10-25T02:30:00+02:00.",
            ),
            Self::MissingHour => locale.pick(
                "This local time is skipped during the clock change. Choose a valid time or enter an ISO timestamp with an offset.",
                "Cette heure locale est sautée lors du changement d’heure. Choisissez une heure valide ou saisissez une date ISO avec un décalage.",
            ),
        }
    }
}

impl ImportDetails {
    pub fn new(cx: &mut Context<Reader>) -> Self {
        let date = cx.new(|cx| {
            TextEntry::localized(
                cx.focus_handle(),
                "Recorded at (YYYY-MM-DD HH:MM)",
                "Date de l’enregistrement (AAAA-MM-JJ HH:MM)",
            )
        });
        Self {
            date,
            suggestion: None,
        }
    }

    pub fn recorded_at(&self, cx: &Context<Reader>) -> Result<Option<ImportDate>, InvalidDate> {
        let text = self.date.read(cx).value().trim();
        if let Some((suggestion, timestamp)) = &self.suggestion
            && text == suggestion
        {
            return Ok(Some(*timestamp));
        }
        if text.is_empty() {
            return Ok(None);
        }
        parse_date(text).map(Some)
    }
}

fn parse_date(text: &str) -> Result<ImportDate, InvalidDate> {
    if let Ok(timestamp) = DateTime::parse_from_rfc3339(text) {
        return Ok(import_date(timestamp));
    }
    let local =
        NaiveDateTime::parse_from_str(text, DATE_FORMAT).map_err(|_| InvalidDate::Format)?;
    match Local.from_local_datetime(&local) {
        LocalResult::Single(timestamp) => Ok(import_date(timestamp.fixed_offset())),
        LocalResult::Ambiguous(_, _) => Err(InvalidDate::Ambiguous),
        LocalResult::None => Err(InvalidDate::MissingHour),
    }
}

fn import_date(timestamp: DateTime<FixedOffset>) -> ImportDate {
    ImportDate {
        utc_offset_minutes: Some(timestamp.offset().local_minus_utc() / 60),
        instant: timestamp.into(),
    }
}

impl Reader {
    pub(super) fn select_import_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(details) = &mut self.recording.import_details else {
            return;
        };
        *details = ImportDetails::new(cx);
        let date = details.date.clone();
        if let Some(title) = &self.recording.title_input {
            let name = path
                .file_stem()
                .and_then(|part| part.to_str())
                .unwrap_or_default();
            title.update(cx, |input, cx| input.set_value(name, cx));
        }
        self.recording.import_file = Some(path.clone());
        let decoder = self.local_setup.decoder();
        cx.spawn(async move |reader, cx| {
            let source = path.clone();
            let guess = cx
                .background_spawn(async move {
                    let timestamp = DateTime::<Local>::from(suggested_import_time(
                        &source,
                        decoder.as_deref(),
                    )?);
                    Some((
                        timestamp.format(DATE_FORMAT).to_string(),
                        import_date(timestamp.fixed_offset()),
                    ))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                if !reader.recording.is_configuring()
                    || !matches!(reader.recording.setup, AudioSetup::Import)
                    || reader.recording.import_file.as_ref() != Some(&path)
                {
                    return;
                }
                if let Some(details) = &mut reader.recording.import_details
                    && details.date == date
                    && details.date.read(cx).value().is_empty()
                    && let Some((text, timestamp)) = guess
                {
                    details
                        .date
                        .update(cx, |input, cx| input.set_value(&text, cx));
                    details.suggestion = Some((text, timestamp));
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_offset_keeps_the_chosen_instant_and_zone_offset() {
        let first = parse_date("2026-10-25T02:30:00+02:00").ok().unwrap();
        let second = parse_date("2026-10-25T02:30:00+01:00").ok().unwrap();
        assert_eq!(first.utc_offset_minutes, Some(120));
        assert_eq!(second.utc_offset_minutes, Some(60));
        assert_eq!(
            second
                .instant
                .duration_since(first.instant)
                .unwrap()
                .as_secs(),
            3600
        );
        assert!(matches!(
            parse_date("2026-02-31 12:00"),
            Err(InvalidDate::Format)
        ));
        assert!(parse_date("2026-10-25 02:30:00+02:00").is_ok());
    }
}
