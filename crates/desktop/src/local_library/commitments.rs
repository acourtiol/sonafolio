use super::*;
use crate::workspace::{self, DISPLAY};
use gpui::{AnyElement, FontWeight};
use localscribe_notebook::{NotebookMoment, Participant, exports::elapsed_stamp};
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

fn name_key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn self_name(participants: &[Participant], configured: &str) -> Option<String> {
    let own: Vec<_> = participants
        .iter()
        .filter(|p| p.is_self && !p.name.trim().is_empty())
        .collect();
    if own.len() > 1 {
        return None;
    }
    let name = own
        .first()
        .map(|p| p.name.as_str())
        .unwrap_or(configured)
        .trim();
    if name.is_empty() {
        return None;
    }
    let key = name_key(name);
    let matching: Vec<_> = participants
        .iter()
        .filter(|p| name_key(&p.name) == key)
        .collect();
    if matching.len() > 1
        || (own.is_empty()
            && matching
                .first()
                .is_some_and(|p| !p.side.eq_ignore_ascii_case("Local")))
    {
        return None;
    }
    Some(key)
}

impl CommitmentList {
    fn load(sessions: Vec<NotebookListing>, configured: String, cancelled: &AtomicBool) -> Self {
        let mut list = Self::default();
        for session in sessions
            .into_iter()
            .filter(|s| !s.archived && !s.matter_ids.is_empty())
        {
            if cancelled.load(Ordering::Relaxed) {
                break;
            }
            let notes = match Notebook::read_annotations(&session.path) {
                Ok(notes) => notes,
                Err(_) => {
                    list.unavailable += 1;
                    continue;
                }
            };
            let mut ids = BTreeSet::new();
            let duplicates: BTreeSet<String> = notes
                .entries
                .iter()
                .filter(|m| m.kind == "Action")
                .filter(|m| m.id.trim().is_empty() || !ids.insert(m.id.as_str()))
                .map(|m| m.id.clone())
                .collect();
            let open: Vec<_> = notes
                .entries
                .into_iter()
                .filter(|moment| {
                    moment.kind == "Action" && !moment.completed() && moment.owner().is_some()
                })
                .collect();
            if open.is_empty() {
                continue;
            }
            let book = match Notebook::open_transcript(&session.path) {
                Ok(book) => book,
                Err(_) => {
                    list.unavailable += 1;
                    continue;
                }
            };
            let Some(name) = self_name(&book.participants, &configured) else {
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
        if library.collections.is_empty() {
            return None;
        }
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
                            .child(locale.pick("Your commitments", "Vos engagements")),
                    )
                    .when(library.collections.len() > 1, |row| {
                        let chosen = library
                            .view
                            .commitment_collection
                            .as_ref()
                            .and_then(|id| library.collections.iter().find(|c| &c.0 == id))
                            .map(|c| c.1.as_str())
                            .unwrap_or_else(|| {
                                locale.pick("All collections", "Toutes les collections")
                            });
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
                locale
                    .pick("All collections", "Toutes les collections")
                    .into(),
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
                    .child(locale.pick("Updating commitment…", "Mise à jour de l’engagement…")),
            );
        } else if library.commitment_scan.is_some() && library.commitments.is_some() {
            section = section.child(
                div()
                    .id("today-commitment-refreshing")
                    .role(Role::Status)
                    .text_sm()
                    .text_color(p.muted)
                    .child(
                        locale.pick("Refreshing commitments…", "Actualisation des engagements…"),
                    ),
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
                            .child(locale.pick(
                                "Finding your open commitments…",
                                "Recherche de vos engagements à faire…",
                            )),
                    )
                    .into_any_element(),
            );
        };
        let matching: Vec<_> = list
            .entries
            .iter()
            .filter(|entry| entry.in_collection(library.view.commitment_collection.as_deref()))
            .collect();
        if matching.is_empty() && !list.needs_identity && list.unavailable == 0 {
            section = section.child(div().text_sm().text_color(p.muted).child(locale.pick(
                "No open commitments in these collections.",
                "Aucun engagement à faire dans ces collections.",
            )));
        }
        let shown = if library.view.commitments_expanded {
            matching.len()
        } else {
            matching.len().min(3)
        };
        for (index, entry) in matching.iter().take(shown).enumerate() {
            let path = entry.path.clone();
            let at = entry.moment.elapsed_ms;
            let source = locale.pick(
                format!("{} · {}", entry.title, elapsed_stamp(at)),
                format!("{} · {}", entry.title, elapsed_stamp(at)),
            );
            let moment = entry.moment.clone();
            let action_path = path.clone();
            let done_label = locale.pick(
                format!("Mark complete · {}", moment.text),
                format!("Marquer comme terminé · {}", moment.text),
            );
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
                            locale.pick("Done", "Terminé").into(),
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
                    locale.pick("Show fewer", "Afficher moins")
                } else {
                    locale.pick("Show all", "Tout afficher")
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
                div().flex().flex_wrap().items_center().gap_2()
                    .child(div().text_sm().text_color(p.muted).child(if identity_missing {
                        locale.pick("Some assignments need your identity.", "Certaines attributions nécessitent votre identité.")
                    } else {
                        locale.pick("Review participant names in meetings with ambiguous assignments.",
                            "Vérifiez les noms des participants dans les réunions aux attributions ambiguës.")
                    }))
                    .when(identity_missing, |row| row.child(button(
                        "today-commitments-identity",
                        locale.pick("Set your identity…", "Définir votre identité…").into(),
                        |reader, cx| {
                            reader.settings_section = crate::settings::Section::General;
                            reader.show_settings(cx);
                        }, cx))),
            );
        }
        if list.unavailable > 0 {
            section = section.child(
                div()
                    .id("today-commitments-unavailable")
                    .role(Role::Status)
                    .text_sm()
                    .text_color(p.muted)
                    .child(locale.pick(
                        format!("{} meetings could not be read.", list.unavailable),
                        format!("{} réunions n’ont pas pu être lues.", list.unavailable),
                    )),
            );
            section = section.child(button(
                "today-commitments-retry",
                locale.pick("Retry", "Réessayer").into(),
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
                        Ok(()) => {
                            reader.status = locale
                                .pick("Commitment completed.", "Engagement terminé.")
                                .into()
                        }
                        Err(error) => {
                            reader.status = locale.pick(
                                format!("Could not update the commitment. {error}"),
                                format!("Impossible de modifier l’engagement. {error}"),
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
            ["Send draft", "Call team"]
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
        assert_eq!(refreshed.entries.len(), 1);
        assert_eq!(refreshed.entries[0].moment.text, "Call team");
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
