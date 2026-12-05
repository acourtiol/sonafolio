use super::*;
use crate::workspace::{self, DISPLAY};
use gpui::{AnyElement, FontWeight};
#[cfg(test)]
use sonafolio_notebook::Participant;
use sonafolio_notebook::{
    NotebookMoment, action_owner_key as name_key, exports::elapsed_stamp,
    personal_action_owner as self_name,
};
use std::collections::BTreeSet;

#[derive(Clone)]
struct Commitment {
    title: String,
    path: PathBuf,
    collections: Vec<String>,
    moment: NotebookMoment,
}

impl Commitment {
    fn in_collection(&self, selected: Option<&str>) -> bool {
        selected.is_none_or(|id| self.collections.iter().any(|entry| entry == id))
    }
}

#[derive(Default)]
pub(super) struct CommitmentList {
    entries: Vec<Commitment>,
    needs_identity: bool,
    unavailable: usize,
}

impl CommitmentList {
    fn load(sessions: Vec<NotebookListing>, configured: String, cancelled: &AtomicBool) -> Self {
        let mut list = Self::default();
        let index = sessions
            .first()
            .and_then(|item| sonafolio_notebook::vocabulary::session_library(&item.path))
            .and_then(|root| sonafolio_library_index::LibraryIndex::open_read_only(root).ok());
        for session in sessions.into_iter().filter(|s| !s.archived) {
            if cancelled.load(Ordering::Relaxed) {
                break;
            }
            let entries = match Notebook::read_annotations(&session.path) {
                Ok(notes) => notes.entries,
                Err(_) => {
                    list.unavailable += 1;
                    continue;
                }
            };
            let mut ids = BTreeSet::new();
            let duplicates: BTreeSet<String> = entries
                .iter()
                .filter(|m| m.kind == "Action")
                .filter(|m| m.id.trim().is_empty() || !ids.insert(m.id.as_str()))
                .map(|m| m.id.clone())
                .collect();
            let open: Vec<_> = entries
                .into_iter()
                .filter(|moment| {
                    moment.kind == "Action"
                        && !moment.text.trim().is_empty()
                        && !moment.completed()
                        && moment.owner().is_some()
                })
                .collect();
            if open.is_empty() {
                continue;
            }
            let people = match index
                .as_ref()
                .and_then(|i| i.current_actions(&session).ok().flatten())
                .map(|(people, _)| people)
            {
                Some(people) => people,
                None => match Notebook::open_transcript(&session.path) {
                    Ok(book) => book.participants,
                    Err(_) => {
                        list.unavailable += 1;
                        continue;
                    }
                },
            };
            let Some(name) = self_name(&people, &configured) else {
                list.needs_identity = true;
                continue;
            };
            for moment in &open {
                if duplicates.contains(moment.id.as_str())
                    || moment.owner().is_none_or(|owner| name_key(owner) != name)
                {
                    continue;
                }
                list.entries.push(Commitment {
                    title: session.title.clone(),
                    path: session.path.clone(),
                    collections: session.matter_ids.clone(),
                    moment: moment.clone(),
                });
            }
        }
        list
    }
}

impl Reader {
    pub(crate) fn has_due_commitments(&self, today: chrono::NaiveDate) -> bool {
        self.local_library
            .as_ref()
            .filter(|library| library.commitment_scan.is_none())
            .and_then(|library| library.commitments.as_ref())
            .is_some_and(|list| {
                list.entries
                    .iter()
                    .any(|entry| entry.moment.due_date().is_some_and(|due| due <= today))
            })
    }

    pub(crate) fn refresh_today_commitments(&mut self, cx: &mut Context<Self>) {
        let Some(library) = &mut self.local_library else {
            return;
        };
        if let Some(previous) = library.commitment_scan.take() {
            previous.store(true, Ordering::Relaxed);
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        library.commitment_scan = Some(Arc::clone(&cancelled));
        let sessions = library.sessions.clone();
        let identity = self.local_identity.name.clone();
        cx.spawn(async move |reader, cx| {
            let task = Arc::clone(&cancelled);
            let result = cx
                .background_spawn(async move { CommitmentList::load(sessions, identity, &task) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                if let Some(library) = &mut reader.local_library
                    && library
                        .commitment_scan
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &cancelled))
                {
                    library.commitment_scan = None;
                    library.commitments = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn render_today_commitments(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let library = self.local_library.as_ref()?;
        let locale = language(cx);
        let p = colors(cx);
        if library.sessions.iter().all(|session| session.archived) {
            return None;
        }
        let filter = library.view.commitment_collection.as_deref().filter(|id| {
            library
                .collections
                .iter()
                .any(|(collection, _)| collection == id)
        });
        let mut section = div()
            .id("today-commitments")
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .font_family(DISPLAY)
                            .text_size(px(27.))
                            .child(locale.text("your-commitments")),
                    )
                    .when(!library.collections.is_empty(), |row| {
                        let chosen = library
                            .view
                            .commitment_collection
                            .as_ref()
                            .and_then(|id| library.collections.iter().find(|c| &c.0 == id))
                            .map(|c| c.1.as_str())
                            .unwrap_or_else(|| locale.text("all-collections"));
                        row.child(
                            button(
                                "today-commitments-filter",
                                chosen.to_owned(),
                                |reader, cx| {
                                    if let Some(library) = &mut reader.local_library {
                                        library.view.commitments_filter_open =
                                            !library.view.commitments_filter_open;
                                        cx.notify();
                                    }
                                },
                                cx,
                            )
                            .aria_expanded(library.view.commitments_filter_open),
                        )
                    }),
            );
        if library.view.commitments_filter_open {
            let mut choices = div().flex().flex_wrap().gap_2().child(button(
                "today-commitments-all",
                locale.text("all-collections").into(),
                |reader, cx| {
                    if let Some(library) = &mut reader.local_library {
                        library.view.commitment_collection = None;
                        library.view.commitments_filter_open = false;
                        cx.notify();
                    }
                },
                cx,
            ));
            for (index, (id, name)) in library.collections.iter().enumerate() {
                let id = id.clone();
                choices = choices.child(button(
                    ("today-commitments-collection", index),
                    name.clone(),
                    move |reader, cx| {
                        if let Some(library) = &mut reader.local_library {
                            library.view.commitment_collection = Some(id.clone());
                            library.view.commitments_filter_open = false;
                            cx.notify();
                        }
                    },
                    cx,
                ));
            }
            section = section.child(choices);
        }
        if library.commitment_saving {
            section = section.child(
                div()
                    .id("today-commitment-saving")
                    .role(Role::Status)
                    .text_sm()
                    .text_color(p.muted)
                    .child(locale.text("updating-commitment")),
            );
        } else if library.commitment_scan.is_some() && library.commitments.is_some() {
            section = section.child(
                div()
                    .id("today-commitment-refreshing")
                    .role(Role::Status)
                    .text_sm()
                    .text_color(p.muted)
                    .child(locale.text("refreshing-commitments")),
            );
        }
        let Some(list) = &library.commitments else {
            return Some(
                section
                    .child(
                        div()
                            .id("today-commitments-loading")
                            .role(Role::Status)
                            .text_sm()
                            .text_color(p.muted)
                            .child(locale.text("finding-your-open-commitments")),
                    )
                    .into_any_element(),
            );
        };
        let mut matching: Vec<_> = list
            .entries
            .iter()
            .filter(|entry| entry.in_collection(filter))
            .collect();
        matching.sort_by_key(|entry| {
            let due = entry.moment.due_date();
            (due.is_none(), due)
        });
        if matching.is_empty() && !list.needs_identity && list.unavailable == 0 {
            section = section.child(
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child(locale.text("no-open-commitments-in-these-collections")),
            );
        }
        let shown = if library.view.commitments_expanded {
            matching.len()
        } else {
            matching.len().min(3)
        };
        let today = chrono::Local::now().date_naive();
        let mut previous_group = None;
        for (index, entry) in matching.iter().take(shown).enumerate() {
            let due = entry.moment.due_date();
            let group = match due {
                Some(date) if date < today => "commitments-overdue",
                Some(_) => "commitments-upcoming",
                None => "commitments-undated",
            };
            if previous_group != Some(group) {
                section = section.child(
                    div()
                        .text_sm()
                        .text_color(p.muted)
                        .child(locale.text(group)),
                );
                previous_group = Some(group);
            }
            let path = entry.path.clone();
            let at = entry.moment.elapsed_ms;
            let source = locale.message(
                "commitments-value",
                &[
                    ("value1", (entry.title).to_string()),
                    ("value2", (elapsed_stamp(at)).to_string()),
                ],
            );
            let moment = entry.moment.clone();
            let action_path = path.clone();
            let done_label =
                locale.message("mark-complete", &[("value1", (moment.text).to_string())]);
            section = section.child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(p.border)
                    .bg(p.surface)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(150.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(moment.text.clone()),
                            )
                            .when_some(due, |row, date| {
                                row.child(div().text_sm().text_color(p.muted).child(
                                    locale.message(
                                        "commitment-due-date",
                                        &[("date", date.to_string())],
                                    ),
                                ))
                            })
                            .child(
                                workspace::action(
                                    ("today-commitment-source", index),
                                    source.clone(),
                                    move |reader, cx| {
                                        reader.open_tool_session_at(
                                            path.clone(),
                                            None,
                                            Some(at),
                                            cx,
                                        )
                                    },
                                    cx,
                                )
                                .text_sm()
                                .text_color(p.accent)
                                .rounded_sm()
                                .focus_visible(|style| style.border_1().border_color(p.accent))
                                .child(source),
                            ),
                    )
                    .child(
                        button(
                            ("today-commitment-done", index),
                            locale.text("commitments-done").into(),
                            move |reader, cx| {
                                reader.complete_today_commitment(
                                    action_path.clone(),
                                    moment.clone(),
                                    cx,
                                )
                            },
                            cx,
                        )
                        .aria_label(done_label),
                    ),
            );
        }
        if matching.len() > 3 {
            section = section.child(button(
                "today-commitments-more",
                if library.view.commitments_expanded {
                    locale.text("show-fewer")
                } else {
                    locale.text("show-all")
                }
                .into(),
                |reader, cx| {
                    if let Some(library) = &mut reader.local_library {
                        library.view.commitments_expanded = !library.view.commitments_expanded;
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        if list.needs_identity {
            let identity_missing = self.local_identity.name.trim().is_empty();
            section = section.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.muted)
                            .child(if identity_missing {
                                locale.text("some-assignments-need-your-identity")
                            } else {
                                locale.text("review-participant-names-in-meetings-with-ambiguous")
                            }),
                    )
                    .when(identity_missing, |row| {
                        row.child(button(
                            "today-commitments-identity",
                            locale.text("set-your-identity").into(),
                            |reader, cx| {
                                reader.settings_section = crate::settings::Section::General;
                                reader.show_settings(cx);
                            },
                            cx,
                        ))
                    }),
            );
        }
        if list.unavailable > 0 {
            section = section.child(
                div()
                    .id("today-commitments-unavailable")
                    .role(Role::Status)
                    .text_sm()
                    .text_color(p.muted)
                    .child(locale.message(
                        "meetings-could-not-be-read",
                        &[("value1", (list.unavailable).to_string())],
                    )),
            );
            section = section.child(button(
                "today-commitments-retry",
                locale.text("retry").into(),
                Reader::refresh_today_commitments,
                cx,
            ));
        }
        Some(section.into_any_element())
    }

    fn complete_today_commitment(
        &mut self,
        path: PathBuf,
        expected: NotebookMoment,
        cx: &mut Context<Self>,
    ) {
        let Some(library) = &mut self.local_library else {
            return;
        };
        if library.commitment_saving {
            return;
        }
        library.commitment_saving = true;
        let root = library.root.clone();
        let locale = language(cx);
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let owner = expected.owner().map(str::to_owned);
                    Notebook::update_action(&path, &expected, owner.as_deref(), true)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                if let Some(library) = &mut reader.local_library
                    && library.root == root
                {
                    library.commitment_saving = false;
                    match result {
                        Ok(()) => reader.status = locale.text("commitment-completed").into(),
                        Err(error) => {
                            reader.status = locale.message(
                                "could-not-update-the-commitment",
                                &[("error", (error).to_string())],
                            )
                        }
                    }
                    reader.refresh_today_commitments(cx);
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
    use serde_json::json;
    use std::fs;

    fn person(name: &str, side: &str, is_self: bool) -> Participant {
        serde_json::from_value(json!({"id":name,"name":name,"side":side,"isSelf":is_self})).unwrap()
    }

    fn session(
        root: &Path,
        id: &str,
        participants: serde_json::Value,
        actions: serde_json::Value,
    ) -> NotebookListing {
        let path = root.join(id);
        fs::create_dir_all(path.join("notebook")).unwrap();
        fs::write(path.join("session.json"), json!({"schemaVersion":4,"id":id,"endedAtUtc":"2026-01-01T10:00:00Z","activeVersion":"v1"}).to_string()).unwrap();
        fs::write(
            path.join("meta.json"),
            json!({"schemaVersion":2,"title":id,"participants":participants}).to_string(),
        )
        .unwrap();
        fs::write(path.join("transcript.jsonl"), "{\"seq\":1,\"kind\":\"Segment\",\"source\":\"Remote\",\"startMs\":0,\"endMs\":3000,\"text\":\"A test\"}\n").unwrap();
        fs::write(
            path.join("notebook/notebook.json"),
            json!({"schemaVersion":1,"entries":actions,"notes":"","slides":[],"drafts":[]})
                .to_string(),
        )
        .unwrap();
        NotebookListing {
            id: id.into(),
            calendar_series_id: None,
            path,
            title: id.into(),
            started_at_utc: None,
            utc_offset_minutes: None,
            duration_ms: 3000,
            app: "Manual".into(),
            imported_format: None,
            system_audio: false,
            matter_ids: vec!["project-a".into()],
            tags: vec![],
            unassigned_speakers: 0,
            archived: false,
            recovered: false,
            edited: false,
            diarised: false,
        }
    }

    fn action(id: &str, owner: Option<&str>, text: &str, completed: bool) -> serde_json::Value {
        json!({"id":id,"kind":"Action","text":text,"elapsedMs":500,"owner":owner,"completed":completed})
    }

    #[test]
    fn identity_uses_meeting_self_and_rejects_namesakes_and_remote_only_matches() {
        assert_eq!(
            self_name(&[person("Élodie Martin", "Local", true)], ""),
            Some("élodie martin".into())
        );
        assert_eq!(
            self_name(
                &[
                    person("Alice", "Local", true),
                    person("ALICE", "Remote", false)
                ],
                "Alice"
            ),
            None
        );
        assert_eq!(
            self_name(&[person("Alice", "Remote", false)], "Alice"),
            None
        );
        assert_eq!(
            self_name(&[person("Alice", "Local", false)], "Alice"),
            Some("alice".into())
        );
        assert_eq!(self_name(&[], ""), None);
        assert_eq!(
            self_name(&[], "  Alice  Smith "),
            Some("alice smith".into())
        );
    }

    #[test]
    fn scan_respects_ownership_archives_collection_scope_and_action_identity() {
        let temp = tempfile::tempdir().unwrap();
        let participants = json!([{"id":"p","name":"Alice","side":"Local","isSelf":true},{"id":"q","name":"Bob","side":"Remote"}]);
        let sessions = vec![
            session(
                temp.path(),
                "meeting-1",
                participants.clone(),
                json!([
                    action("one", Some(" Alice "), "Send draft", false),
                    action("two", Some("alice"), "Call team", false),
                    action("done", Some("Alice"), "Finished", true),
                    action("other", Some("Bob"), "Bob's task", false),
                    action("none", None, "Unassigned", false),
                    action("duplicate", Some("Alice"), "Duplicated", false),
                    action("duplicate", Some("Alice"), "Duplicated finished", true)
                ]),
            ),
            session(
                temp.path(),
                "meeting-2",
                json!([
                    {"id":"p","name":"Alice","side":"Local","isSelf":true},
                    {"id":"q","name":"Alice","side":"Remote"}
                ]),
                json!([action("ambiguous", Some("Alice"), "Ambiguous", false)]),
            ),
            session(
                temp.path(),
                "meeting-3",
                participants.clone(),
                json!([action("unlinked", Some("Alice"), "Unlinked", false)]),
            ),
            session(
                temp.path(),
                "meeting-4",
                participants,
                json!([action("archived", Some("Alice"), "Archived", false)]),
            ),
        ];
        let mut sessions = sessions;
        sessions[2].matter_ids.clear();
        sessions[3].archived = true;
        let cancel = AtomicBool::new(false);
        let list = CommitmentList::load(sessions.clone(), String::new(), &cancel);
        assert_eq!(
            list.entries
                .iter()
                .map(|e| e.moment.text.as_str())
                .collect::<Vec<_>>(),
            ["Send draft", "Call team", "Unlinked"]
        );
        assert!(list.needs_identity);
        assert!(list.entries[0].in_collection(None));
        assert!(list.entries[0].in_collection(Some("project-a")));
        assert!(!list.entries[0].in_collection(Some("project-b")));
        assert_eq!(
            list.entries[0].moment.elapsed_ms,
            list.entries[1].moment.elapsed_ms
        );
        let item = &list.entries[0];
        Notebook::update_action(&item.path, &item.moment, item.moment.owner(), true).unwrap();
        let refreshed = CommitmentList::load(sessions, String::new(), &cancel);
        assert_eq!(refreshed.entries.len(), 2);
        assert_eq!(refreshed.entries[0].moment.text, "Call team");
        assert_eq!(refreshed.entries[1].moment.text, "Unlinked");
        assert!(!refreshed.entries[1].in_collection(Some("project-a")));
        assert!(
            Notebook::update_action(&item.path, &item.moment, item.moment.owner(), true).is_err()
        );
    }

    #[test]
    fn missing_identity_and_cancelled_scans_do_not_infer_assignments() {
        let temp = tempfile::tempdir().unwrap();
        let listing = session(
            temp.path(),
            "meeting",
            json!([]),
            json!([action("one", Some("Alice"), "Task", false)]),
        );
        let list = CommitmentList::load(
            vec![listing.clone()],
            String::new(),
            &AtomicBool::new(false),
        );
        assert!(list.needs_identity);
        assert!(list.entries.is_empty());
        let list = CommitmentList::load(
            vec![listing.clone()],
            "Alice".into(),
            &AtomicBool::new(false),
        );
        assert_eq!(list.entries.len(), 1);
        assert!(
            CommitmentList::load(vec![listing], "Alice".into(), &AtomicBool::new(true))
                .entries
                .is_empty()
        );
    }
}
