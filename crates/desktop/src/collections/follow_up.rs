use super::*;
use localscribe_notebook::{NotebookMoment, exports::elapsed_stamp};

struct MeetingMoments {
    title: String,
    path: PathBuf,
    moments: Vec<NotebookMoment>,
}

pub(super) struct FollowUp {
    meetings: Vec<MeetingMoments>,
    unavailable: usize,
}

impl FollowUp {
    fn load(sessions: Vec<NotebookListing>) -> Self {
        let mut meetings = Vec::new();
        let mut unavailable = 0;
        for session in sessions {
            match Notebook::read_annotations(&session.path) {
                Ok(notes) => {
                    let mut moments: Vec<_> = notes
                        .entries
                        .into_iter()
                        .filter(|m| matches!(m.kind.as_str(), "Decision" | "Question" | "Action"))
                        .collect();
                    moments.sort_by_key(|m| m.elapsed_ms);
                    if !moments.is_empty() {
                        meetings.push(MeetingMoments {
                            title: session.title,
                            path: session.path,
                            moments,
                        });
                    }
                }
                Err(_) => unavailable += 1,
            }
        }
        Self {
            meetings,
            unavailable,
        }
    }

    pub(super) fn render(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let mut view = div()
            .id("project-follow-up")
            .flex()
            .flex_col()
            .min_h_0()
            .gap_3()
            .overflow_y_scroll()
            .child(button(
                "follow-up-close",
                locale
                    .pick("Back to collection", "Retour à la collection")
                    .into(),
                Reader::close_collection_editor,
                cx,
            ));
        if self.meetings.is_empty() {
            view = view.child(locale.pick("Mark an action, decision or question in a meeting to see it here.",
                "Marquez une action, une décision ou une question dans une réunion pour la retrouver ici."));
        }
        let mut index = 0usize;
        for meeting in &self.meetings {
            view = view.child(div().text_lg().child(meeting.title.clone()));
            for m in &meeting.moments {
                let name = match (m.kind.as_str(), m.completed()) {
                    ("Action", true) => locale.pick("Completed action", "Action terminée"),
                    ("Action", false) => locale.pick("Open action", "Action à faire"),
                    ("Decision", _) => locale.pick("Decision", "Décision"),
                    _ => "Question",
                };
                let owner = m
                    .owner()
                    .map(|name| format!(" · {name}"))
                    .unwrap_or_default();
                let at = m.elapsed_ms;
                let path = meeting.path.clone();
                view = view.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .child(button(
                            ("follow-up-source", index),
                            format!("{} · {name}{owner}", elapsed_stamp(at)),
                            move |r, cx| r.open_tool_session_at(path.clone(), None, Some(at), cx),
                            cx,
                        ))
                        .child(m.text.clone()),
                );
                index += 1;
            }
        }
        if self.unavailable > 0 {
            view = view.child(locale.pick(
                format!("{} notebooks could not be read.", self.unavailable),
                format!("{} carnets n’ont pas pu être lus.", self.unavailable),
            ));
        }
        view
    }
}

impl Reader {
    pub(super) fn open_project_follow_up(&mut self, cx: &mut Context<Self>) {
        let Some(LibraryTools::Collections(tool)) = &self.tools else {
            return;
        };
        let Some(matter) = &tool.selected else { return };
        let id = matter.matter.id.clone();
        self.run_collection(
            language(cx).pick(
                "Reading meeting moments…",
                "Lecture des moments des réunions…",
            ),
            move |root| {
                let matter =
                    matters::open_with_sessions(&root, &id)?.ok_or_else(collection_missing)?;
                Ok(FollowUp::load(matter.sessions))
            },
            |tool, view| tool.edit = Some(CollectionEdit::FollowUp(view)),
            cx,
        );
    }
}
