use super::*;
use crate::appearance::Palette;
use crate::workspace::{self, DISPLAY};
use chrono::{DateTime, Datelike, Duration, Local, Utc};
use gpui::{AnyElement, FontWeight};
use sha2::Digest;
use sonafolio_notebook::{NotebookAnnotations, NotebookMoment};
use std::{collections::HashSet, fs, io, io::Write as _, sync::atomic::Ordering};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct WeeklyReviewSettings {
    pub(super) auto_show: bool,
    last_shown_week: Option<String>,
}

fn settings_path(root: &Path) -> Option<PathBuf> {
    let directory = sonafolio_notebook::vocabulary::store::user_settings_dir()?;
    let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let digest = hex::encode(sha2::Sha256::digest(
        canonical.as_os_str().as_encoded_bytes(),
    ));
    Some(directory.join(format!("weekly-review-{digest}.json")))
}

pub(super) fn load_settings(root: &Path) -> WeeklyReviewSettings {
    settings_path(root)
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_settings(root: &Path, settings: &WeeklyReviewSettings) -> io::Result<()> {
    let path = settings_path(root)
        .ok_or_else(|| io::Error::other("Local settings folder is unavailable."))?;
    let directory = path.parent().expect("settings path has parent");
    fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(temporary.as_file_mut(), settings).map_err(io::Error::other)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn current_week() -> String {
    let week = Local::now().iso_week();
    format!("{}-W{:02}", week.year(), week.week())
}

const SESSION_SCAN_LIMIT: usize = 500;
const ANNOTATIONS_BYTE_LIMIT: u64 = 512 * 1024;
const MOMENT_LIMIT: usize = 100;

#[derive(Clone, Debug, Default)]
pub(super) struct WeeklyReview {
    pub decisions: Vec<WeeklyMoment>,
    pub commitments: Vec<WeeklyMoment>,
    pub unavailable: usize,
    pub truncated: bool,
}

#[derive(Clone, Debug)]
pub(super) struct WeeklyMoment {
    pub title: String,
    pub path: PathBuf,
    pub collections: Vec<String>,
    pub started_at_utc: Option<String>,
    pub moment: NotebookMoment,
}

impl WeeklyMoment {
    fn in_collection(&self, selected: Option<&str>) -> bool {
        selected.is_none_or(|id| self.collections.iter().any(|entry| entry == id))
    }
}

/// Reads only bounded local notebook annotations. No transcript or media is opened.
pub(super) fn collect(
    sessions: &[NotebookListing],
    now: DateTime<Utc>,
    cancelled: &AtomicBool,
) -> Option<WeeklyReview> {
    let since = now - Duration::days(7);
    let mut review = WeeklyReview {
        truncated: sessions.len() > SESSION_SCAN_LIMIT,
        ..WeeklyReview::default()
    };
    for session in sessions.iter().take(SESSION_SCAN_LIMIT) {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        if session.archived {
            continue;
        }
        let started = session
            .started_at_utc
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.with_timezone(&Utc));
        let recent = started.is_some_and(|date| date >= since && date <= now);
        let annotations = match read_bounded_annotations(&session.path) {
            Ok(annotations) => annotations,
            Err(_) => {
                review.unavailable += 1;
                continue;
            }
        };
        let mut seen_ids = HashSet::new();
        for moment in annotations.entries {
            if moment.id.trim().is_empty() || !seen_ids.insert(moment.id.clone()) {
                continue;
            }
            if recent && moment.kind == "Decision" && !moment.text.trim().is_empty() {
                review.decisions.push(WeeklyMoment {
                    title: session.title.clone(),
                    path: session.path.clone(),
                    collections: session.matter_ids.clone(),
                    started_at_utc: session.started_at_utc.clone(),
                    moment: moment.clone(),
                });
            }
            if moment.kind == "Action" && !moment.text.trim().is_empty() && !moment.completed() {
                review.commitments.push(WeeklyMoment {
                    title: session.title.clone(),
                    path: session.path.clone(),
                    collections: session.matter_ids.clone(),
                    started_at_utc: session.started_at_utc.clone(),
                    moment,
                });
            }
        }
    }
    review.decisions.sort_by(|left, right| {
        right
            .started_at_utc
            .cmp(&left.started_at_utc)
            .then_with(|| right.moment.elapsed_ms.cmp(&left.moment.elapsed_ms))
    });
    review.commitments.sort_by(|left, right| {
        left.moment
            .due_date()
            .cmp(&right.moment.due_date())
            .then_with(|| right.started_at_utc.cmp(&left.started_at_utc))
    });
    if review.decisions.len() > MOMENT_LIMIT {
        review.decisions.truncate(MOMENT_LIMIT);
        review.truncated = true;
    }
    if review.commitments.len() > MOMENT_LIMIT {
        review.commitments.truncate(MOMENT_LIMIT);
        review.truncated = true;
    }
    Some(review)
}

fn read_bounded_annotations(path: &Path) -> io::Result<NotebookAnnotations> {
    let notebook_dir = path.join("notebook");
    match fs::symlink_metadata(&notebook_dir) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Meeting notes folder is not a regular directory.",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Notebook::read_annotations(path);
        }
        Err(error) => return Err(error),
    }
    let file = notebook_dir.join("notebook.json");
    match fs::symlink_metadata(&file) {
        Ok(metadata)
            if metadata.file_type().is_file() && metadata.len() <= ANNOTATIONS_BYTE_LIMIT =>
        {
            Notebook::read_annotations(path)
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Meeting notes are not a regular file or exceed the review limit.",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Notebook::read_annotations(path),
        Err(error) => Err(error),
    }
}

impl Reader {
    pub(crate) fn maybe_auto_open_weekly_review(&mut self, cx: &mut Context<Reader>) {
        let Some(library) = &mut self.local_library else {
            return;
        };
        let week = current_week();
        if !library.weekly_review_settings.auto_show
            || library.weekly_review_settings.last_shown_week.as_deref() == Some(&week)
        {
            return;
        }
        library.weekly_review_settings.last_shown_week = Some(week);
        let settings = library.weekly_review_settings.clone();
        let root = library.root.clone();
        if let Err(error) = save_settings(&root, &settings) {
            self.status = language(cx).message(
                "could-not-update-weekly-review",
                &[("error", error.to_string())],
            );
        }
        self.retry_weekly_review(cx);
    }

    pub(crate) fn toggle_weekly_review_auto_show(&mut self, cx: &mut Context<Reader>) {
        let Some(library) = &mut self.local_library else {
            return;
        };
        library.weekly_review_settings.auto_show = !library.weekly_review_settings.auto_show;
        let settings = library.weekly_review_settings.clone();
        let root = library.root.clone();
        if let Err(error) = save_settings(&root, &settings) {
            library.weekly_review_settings.auto_show = !settings.auto_show;
            self.status = language(cx).message(
                "could-not-update-weekly-review",
                &[("error", error.to_string())],
            );
        }
        cx.notify();
    }

    pub(crate) fn toggle_weekly_review(&mut self, cx: &mut Context<Reader>) {
        let Some(library) = &mut self.local_library else {
            return;
        };
        library.view.weekly_review_expanded = !library.view.weekly_review_expanded;
        let load = library.view.weekly_review_expanded
            && library.weekly_review.is_none()
            && library.weekly_review_scan.is_none();
        cx.notify();
        if load {
            self.open_weekly_review(cx);
        }
    }

    pub(crate) fn open_weekly_review(&mut self, cx: &mut Context<Reader>) {
        let Some(library) = &mut self.local_library else {
            return;
        };
        library.view.weekly_review_expanded = true;
        if library.weekly_review.is_some() || library.weekly_review_scan.is_some() {
            cx.notify();
            return;
        }
        let sessions = library.sessions.clone();
        let now = Utc::now();
        let cancelled = Arc::new(AtomicBool::new(false));
        library.weekly_review_scan = Some(Arc::clone(&cancelled));
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let task = Arc::clone(&cancelled);
            let review = cx
                .background_spawn(async move { collect(&sessions, now, &task) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                if let Some(library) = &mut reader.local_library
                    && library
                        .weekly_review_scan
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &cancelled))
                {
                    library.weekly_review_scan = None;
                    if let Some(review) = review {
                        library.weekly_review = Some(review);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn retry_weekly_review(&mut self, cx: &mut Context<Reader>) {
        if let Some(library) = &mut self.local_library {
            library.weekly_review = None;
            if let Some(previous) = library.weekly_review_scan.take() {
                previous.store(true, Ordering::Relaxed);
            }
        }
        self.open_weekly_review(cx);
    }

    pub(super) fn render_today_weekly_review(
        &self,
        cx: &mut Context<Reader>,
    ) -> Option<AnyElement> {
        let library = self.local_library.as_ref()?;
        let locale = language(cx);
        let palette = colors(cx);
        let selected = library
            .view
            .commitment_collection
            .as_deref()
            .filter(|id| library.collections.iter().any(|(known, _)| known == id));
        let selected_name = selected
            .and_then(|id| library.collections.iter().find(|(known, _)| known == id))
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| locale.text("all-collections").to_owned());
        let decisions = library.weekly_review.as_ref().map(|review| {
            review
                .decisions
                .iter()
                .filter(|item| item.in_collection(selected))
                .collect::<Vec<_>>()
        });
        let commitments = library.weekly_review.as_ref().map(|review| {
            review
                .commitments
                .iter()
                .filter(|item| item.in_collection(selected))
                .collect::<Vec<_>>()
        });
        let mut section = div()
            .id("today-weekly-review")
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_family(DISPLAY)
                                    .text_size(px(24.))
                                    .child(locale.text("weekly-review-title")),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(palette.muted)
                                    .child(locale.text("weekly-review-intro")),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette.muted)
                            .child(selected_name),
                    )
                    .child(button(
                        "today-weekly-review-toggle",
                        if library.view.weekly_review_expanded {
                            locale.text("weekly-review-hide").into()
                        } else {
                            locale.text("weekly-review-open").into()
                        },
                        Reader::toggle_weekly_review,
                        cx,
                    ))
                    .child(crate::controls::checkbox(
                        "today-weekly-review-auto-show",
                        locale.text("weekly-review-auto-show"),
                        library.weekly_review_settings.auto_show,
                        Reader::toggle_weekly_review_auto_show,
                        cx,
                    )),
            );
        if !library.view.weekly_review_expanded {
            return Some(section.into_any_element());
        }
        if library.weekly_review_scan.is_some() {
            section = section.child(
                div()
                    .id("today-weekly-review-loading")
                    .role(Role::Status)
                    .text_sm()
                    .text_color(palette.muted)
                    .child(locale.text("weekly-review-loading")),
            );
            return Some(section.into_any_element());
        }
        let Some(review) = &library.weekly_review else {
            return Some(
                section
                    .child(button(
                        "today-weekly-review-load",
                        locale.text("weekly-review-open").into(),
                        Reader::open_weekly_review,
                        cx,
                    ))
                    .into_any_element(),
            );
        };
        let decisions = decisions.unwrap_or_default();
        let commitments = commitments.unwrap_or_default();
        if decisions.is_empty() && commitments.is_empty() {
            section = section.child(
                div()
                    .id("today-weekly-review-empty")
                    .text_sm()
                    .text_color(palette.muted)
                    .child(locale.text("weekly-review-empty")),
            );
        }
        if !decisions.is_empty() {
            section = section.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(locale.message(
                        "weekly-review-decisions",
                        &[("value1", decisions.len().to_string())],
                    )),
            );
            for (index, item) in decisions.iter().enumerate() {
                section = section.child(render_item(item, index, true, palette, locale, cx));
            }
        }
        if !commitments.is_empty() {
            section = section.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(locale.message(
                        "weekly-review-commitments",
                        &[("value1", commitments.len().to_string())],
                    )),
            );
            for (index, item) in commitments.iter().enumerate() {
                section = section.child(render_item(item, index, false, palette, locale, cx));
            }
        }
        if review.unavailable > 0 {
            section = section.child(
                div()
                    .id("today-weekly-review-unavailable")
                    .role(Role::Status)
                    .text_sm()
                    .text_color(palette.muted)
                    .child(locale.message(
                        "weekly-review-unavailable",
                        &[("value1", review.unavailable.to_string())],
                    )),
            );
            section = section.child(button(
                "today-weekly-review-retry",
                locale.text("retry").into(),
                Reader::retry_weekly_review,
                cx,
            ));
        }
        if review.unavailable == 0 {
            section = section.child(button(
                "today-weekly-review-refresh",
                locale.text("refresh").into(),
                Reader::retry_weekly_review,
                cx,
            ));
        }
        if review.truncated {
            section = section.child(
                div()
                    .text_sm()
                    .text_color(palette.muted)
                    .child(locale.text("weekly-review-limited")),
            );
        }
        Some(section.into_any_element())
    }
}

fn render_item(
    item: &WeeklyMoment,
    index: usize,
    decision: bool,
    palette: Palette,
    locale: Language,
    cx: &mut Context<Reader>,
) -> AnyElement {
    let path = item.path.clone();
    let at = item.moment.elapsed_ms;
    let timestamp = crate::timestamp(at);
    let source = locale.message(
        "weekly-review-source",
        &[("title", item.title.clone()), ("timestamp", timestamp)],
    );
    div()
        .id((
            if decision {
                "weekly-decision"
            } else {
                "weekly-action"
            },
            index,
        ))
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(palette.border)
        .child(
            div()
                .flex_1()
                .min_w(px(140.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(item.moment.text.clone()),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child(item.title.clone()),
                ),
        )
        .child(
            workspace::action(
                (
                    if decision {
                        "weekly-review-decision-source"
                    } else {
                        "weekly-review-action-source"
                    },
                    index,
                ),
                source.clone(),
                move |reader, cx| reader.open_tool_session_at(path.clone(), None, Some(at), cx),
                cx,
            )
            .text_sm()
            .text_color(palette.accent)
            .rounded_sm()
            .focus_visible(|style| style.border_1().border_color(palette.accent))
            .child(source),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    fn listing(path: PathBuf, title: &str, started: &str, collections: &[&str]) -> NotebookListing {
        NotebookListing {
            id: title.to_owned(),
            calendar_series_id: None,
            path,
            title: title.to_owned(),
            started_at_utc: Some(started.to_owned()),
            utc_offset_minutes: Some(0),
            duration_ms: 60_000,
            app: String::new(),
            imported_format: None,
            system_audio: false,
            matter_ids: collections.iter().map(|id| (*id).to_owned()).collect(),
            tags: Vec::new(),
            unassigned_speakers: 0,
            archived: false,
            recovered: false,
            edited: false,
            diarised: false,
        }
    }

    fn write_moments(path: &Path, entries: serde_json::Value) {
        fs::create_dir_all(path.join("notebook")).unwrap();
        fs::write(
            path.join("notebook/notebook.json"),
            serde_json::to_vec(&json!({"entries": entries})).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn weekly_review_links_recent_decisions_and_scopes_both_lists_to_collection() {
        let temp = tempfile::tempdir().unwrap();
        let recent_a = temp.path().join("recent-a");
        let recent_b = temp.path().join("recent-b");
        let old_a = temp.path().join("old-a");
        write_moments(
            &recent_a,
            json!([
                {"id":"d-a","kind":"Decision","elapsedMs":12000,"text":"Approve the draft"},
                {"id":"a-a","kind":"Action","elapsedMs":18000,"text":"Send the draft","owner":"Alex","completed":false},
                {"id":"done","kind":"Action","elapsedMs":20000,"text":"Already done","completed":true}
            ]),
        );
        write_moments(
            &recent_b,
            json!([
                {"id":"d-b","kind":"Decision","elapsedMs":5000,"text":"Use the other plan"},
                {"id":"a-b","kind":"Action","elapsedMs":9000,"text":"Check with Morgan","completed":false}
            ]),
        );
        write_moments(
            &old_a,
            json!([
                {"id":"old-d","kind":"Decision","elapsedMs":3000,"text":"Old decision"},
                {"id":"old-a","kind":"Action","elapsedMs":6000,"text":"Keep the old follow-up open","completed":false}
            ]),
        );
        let sessions = vec![
            listing(
                recent_a.clone(),
                "Recent A",
                "2026-04-09T10:00:00Z",
                &["matter-a"],
            ),
            listing(recent_b, "Recent B", "2026-04-08T10:00:00Z", &["matter-b"]),
            listing(
                old_a.clone(),
                "Old A",
                "2026-03-20T10:00:00Z",
                &["matter-a"],
            ),
        ];
        let now = Utc.with_ymd_and_hms(2026, 4, 10, 12, 0, 0).unwrap();
        let review = collect(&sessions, now, &AtomicBool::new(false)).unwrap();
        let decisions = review
            .decisions
            .iter()
            .filter(|item| item.in_collection(Some("matter-a")))
            .collect::<Vec<_>>();
        let actions = review
            .commitments
            .iter()
            .filter(|item| item.in_collection(Some("matter-a")))
            .collect::<Vec<_>>();
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].moment.text, "Approve the draft");
        assert_eq!(decisions[0].path, recent_a);
        assert_eq!(actions.len(), 2);
        assert!(actions.iter().any(|item| item.path == old_a));
        assert!(
            actions
                .iter()
                .all(|item| item.collections == vec!["matter-a".to_owned()])
        );
        assert!(
            review
                .decisions
                .iter()
                .all(|item| item.moment.text != "Old decision")
        );
    }
}
