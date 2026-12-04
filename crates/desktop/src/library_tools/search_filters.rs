use super::LibraryTools;
use crate::{Reader, appearance::language, button, text_entry::TextEntry};
use chrono::{Local, NaiveDate, SecondsFormat, TimeZone, Utc};
use gpui::{Context, Entity, Role, div, prelude::*};
use sonafolio_notebook::{
    matters::{self, MatterIndexEntry},
    search::SearchQuery,
};

const APPS: [&str; 5] = ["Teams", "Zoom", "Webex", "Manual", "Browser"];

pub(super) struct Filters {
    visible: bool,
    collections: Option<Vec<MatterIndexEntry>>,
    collection: Option<String>,
    app: Option<&'static str>,
    from: Entity<TextEntry>,
    through: Entity<TextEntry>,
}

impl Filters {
    pub fn scope(&self, cx: &Context<Reader>) -> String {
        let locale = language(cx);
        let collection = self
            .collection
            .as_deref()
            .and_then(|id| self.collections.as_ref()?.iter().find(|item| item.id == id));
        let mut parts = vec![
            collection
                .map_or(locale.pick("All meetings", "Toutes les réunions"), |item| {
                    item.name.as_str()
                })
                .to_owned(),
        ];
        if let Some(app) = self.app {
            parts.push(
                match app {
                    "Manual" => locale.pick("Manual recording", "Enregistrement manuel"),
                    "Browser" => locale.pick("Browser", "Navigateur"),
                    app => app,
                }
                .into(),
            );
        }
        for (field, prefix) in [
            (&self.from, locale.pick("From", "Du")),
            (&self.through, locale.pick("Through", "Au")),
        ] {
            let value = field.read(cx).value().trim();
            if !value.is_empty() {
                if date(value).is_none() {
                    parts.push(locale.pick("Check dates", "Vérifier les dates").into());
                    break;
                }
                parts.push(format!("{prefix} {value}"));
            }
        }
        parts.join(" · ")
    }

    pub fn new(cx: &mut Context<Reader>) -> Self {
        Self {
            visible: false,
            collections: None,
            collection: None,
            app: None,
            from: cx.new(|cx| {
                TextEntry::localized(cx.focus_handle(), "From (YYYY-MM-DD)", "Du (AAAA-MM-JJ)")
            }),
            through: cx.new(|cx| {
                TextEntry::localized(cx.focus_handle(), "Through (YYYY-MM-DD)", "Au (AAAA-MM-JJ)")
            }),
        }
    }

    pub fn render(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let filters = div()
            .id("search-filters")
            .flex()
            .flex_col()
            .gap_2()
            .child(button(
                "toggle-search-filters",
                format!(
                    "{} · {}",
                    if self.visible {
                        locale.pick("Hide filters", "Masquer les filtres")
                    } else {
                        locale.pick("Filters", "Filtres")
                    },
                    self.scope(cx)
                ),
                Reader::toggle_search_filters,
                cx,
            ));
        if !self.visible {
            return filters;
        }
        let mut collection_options = vec![(
            None,
            locale
                .pick("All collections", "Toutes les collections")
                .into(),
            true,
        )];
        collection_options.extend(self.collections.iter().flatten().map(|collection| {
            let label = match &collection.reference {
                Some(reference) => format!("{} · {reference}", collection.name),
                None => collection.name.clone(),
            };
            (Some(collection.id.clone()), label.into(), true)
        }));
        let collection_label = locale.pick("Collection", "Collection");
        let collections = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(collection_label)
            .child(crate::controls::select(
                "search-collection",
                collection_label,
                Some(self.collection.clone()),
                collection_options,
                None,
                Reader::set_search_collection,
                cx,
            ));
        let mut app_options = vec![(
            None,
            locale.pick("All apps", "Toutes les applications").into(),
            true,
        )];
        app_options.extend(APPS.into_iter().map(|app| {
            let label = match app {
                "Manual" => locale.pick("Manual recording", "Enregistrement manuel"),
                "Browser" => locale.pick("Browser", "Navigateur"),
                app => app,
            };
            (Some(app), label.into(), true)
        }));
        let app_label = locale.pick("Meeting app", "Application de réunion");
        let apps = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(app_label)
            .child(crate::controls::select(
                "search-app",
                app_label,
                Some(self.app),
                app_options,
                None,
                Reader::set_search_app,
                cx,
            ));
        filters.child(collections).child(apps).child(
            div()
                .id("search-dates")
                .role(Role::Group)
                .aria_label(locale.pick("Date range", "Plage de dates"))
                .flex()
                .gap_2()
                .child(self.from.clone())
                .child(self.through.clone()),
        )
    }

    pub fn query(&self, text: String, cx: &Context<Reader>) -> Result<SearchQuery, String> {
        let locale = language(cx);
        let invalid = || {
            locale
                .pick(
                    "Enter dates as YYYY-MM-DD.",
                    "Saisissez les dates au format AAAA-MM-JJ.",
                )
                .to_owned()
        };
        let from = date(self.from.read(cx).value()).ok_or_else(invalid)?;
        let through = date(self.through.read(cx).value()).ok_or_else(invalid)?;
        if from
            .zip(through)
            .is_some_and(|(from, through)| from > through)
        {
            return Err(locale
                .pick(
                    "The end date must be on or after the start date.",
                    "La date de fin doit être égale ou postérieure à la date de début.",
                )
                .into());
        }
        let from_utc = from.and_then(day_start);
        let to_utc = through.and_then(|day| day.succ_opt()).and_then(day_start);
        if from.is_some() && from_utc.is_none() || through.is_some() && to_utc.is_none() {
            return Err(locale
                .pick(
                    "The selected date range is unavailable in your time zone.",
                    "La plage de dates choisie est indisponible dans votre fuseau horaire.",
                )
                .into());
        }
        Ok(SearchQuery {
            text,
            matter_id: self.collection.clone(),
            from_utc,
            to_utc,
            app: self.app.map(str::to_owned),
        })
    }
}

fn date(value: &str) -> Option<Option<NaiveDate>> {
    let value = value.trim();
    if value.is_empty() {
        Some(None)
    } else {
        NaiveDate::parse_from_str(value, "%Y-%m-%d").ok().map(Some)
    }
}

fn day_start(day: NaiveDate) -> Option<String> {
    let midnight = day.and_hms_opt(0, 0, 0)?;
    // At some daylight transitions midnight skips forward or repeats. Use the first
    // representable instant on the selected day (or the next day after a skipped date).
    (0..=24 * 60)
        .find_map(|minutes| {
            let wall_time = midnight.checked_add_signed(chrono::TimeDelta::minutes(minutes))?;
            Local.from_local_datetime(&wall_time).earliest()
        })
        .map(|time| {
            time.with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Secs, true)
        })
}

impl Reader {
    fn toggle_search_filters(&mut self, cx: &mut Context<Self>) {
        let Some(LibraryTools::Search(tool)) = &mut self.tools else {
            return;
        };
        tool.filters.visible = !tool.filters.visible;
        cx.notify();
        if !tool.filters.visible || tool.filters.collections.is_some() {
            return;
        }
        let root = tool.root.clone();
        let query = tool.query.entity_id();
        cx.spawn(async move |reader, cx| {
            let collections = cx
                .background_spawn(async move {
                    matters::list(&root).map_or_else(|_| Vec::new(), |index| index.matters)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                if let Some(LibraryTools::Search(tool)) = &mut reader.tools
                    && tool.query.entity_id() == query
                {
                    tool.filters.collections = Some(collections);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn set_search_collection(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if let Some(LibraryTools::Search(tool)) = &mut self.tools {
            tool.filters.collection = id;
            cx.notify();
        }
    }

    fn set_search_app(&mut self, app: Option<&'static str>, cx: &mut Context<Self>) {
        if let Some(LibraryTools::Search(tool)) = &mut self.tools {
            tool.filters.app = app;
            cx.notify();
        }
    }
}
