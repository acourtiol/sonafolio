use super::*;
use sonafolio_notebook::{
    NotebookMoment,
    exports::{
        MomentSelection, PreparedMomentClip, elapsed_stamp, export_prepared_moment_clips,
        prepare_moment_selection,
    },
};
use std::collections::BTreeSet;

struct MeetingMoments {
    id: String,
    title: String,
    started_at_utc: Option<String>,
    path: PathBuf,
    moments: Vec<FollowUpMoment>,
}

struct FollowUpMoment {
    moment: NotebookMoment,
}

pub(super) struct FollowUp {
    meetings: Vec<MeetingMoments>,
    unavailable: usize,
    selected: BTreeSet<(PathBuf, String)>,
    review_job: Option<uuid::Uuid>,
    review_clips: Option<Vec<PreparedMomentClip>>,
    review_error: String,
    audio_available: bool,
    include_audio: bool,
    export_job: Option<uuid::Uuid>,
    export_message: String,
}

impl FollowUp {
    fn load(sessions: Vec<NotebookListing>) -> Self {
        let mut meetings = Vec::new();
        let mut unavailable = 0;
        for session in sessions {
            let path = match session.path.canonicalize() {
                Ok(path) => path,
                Err(_) => {
                    unavailable += 1;
                    continue;
                }
            };
            match Notebook::read_annotations(&path) {
                Ok(notes) => {
                    let mut moments: Vec<_> = notes
                        .entries
                        .into_iter()
                        .filter(|m| {
                            matches!(
                                m.kind.as_str(),
                                "Decision" | "Question" | "Action" | "Bookmark"
                            )
                        })
                        .collect();
                    moments.sort_by_key(|m| m.elapsed_ms);
                    if !moments.is_empty() {
                        meetings.push(MeetingMoments {
                            id: session.id,
                            title: session.title,
                            started_at_utc: session.started_at_utc,
                            path,
                            moments: moments
                                .into_iter()
                                .map(|moment| FollowUpMoment { moment })
                                .collect(),
                        });
                    }
                }
                Err(_) => unavailable += 1,
            }
        }
        Self {
            meetings,
            unavailable,
            selected: BTreeSet::new(),
            review_job: None,
            review_clips: None,
            review_error: String::new(),
            audio_available: false,
            include_audio: false,
            export_job: None,
            export_message: String::new(),
        }
    }

    pub(super) fn render(&self, cx: &mut Context<Reader>) -> gpui::Stateful<gpui::Div> {
        let locale = language(cx);
        let mut view = div()
            .id("project-follow-up")
            .flex()
            .flex_col()
            .min_h_0()
            .flex_1()
            .gap_3()
            .child(button(
                "follow-up-close",
                locale
                    .pick("Back to collection", "Retour à la collection")
                    .into(),
                Reader::close_collection_editor,
                cx,
            ));
        if self.review_clips.is_some() {
            return self.render_review(view, cx);
        }
        view = view.overflow_y_scroll();
        if self.review_job.is_some() {
            view = view.child(
                div()
                    .id("follow-up-review-preparing")
                    .role(gpui::Role::Status)
                    .child(locale.pick(
                        "Preparing the selected moments for review…",
                        "Préparation des moments sélectionnés pour la relecture…",
                    )),
            );
        }
        if !self.review_error.is_empty() {
            view = view.child(
                div()
                    .id("follow-up-review-error")
                    .role(gpui::Role::Status)
                    .child(self.review_error.clone()),
            );
        }
        if self.meetings.is_empty() {
            view = view.child(locale.pick("Mark an action, decision or question in a meeting to see it here.",
                "Marquez une action, une décision ou une question dans une réunion pour la retrouver ici."));
        }
        if !self.selected.is_empty() {
            view = view.child(button(
                "follow-up-review-selection",
                locale
                    .pick(
                        format!("Review {} selected moments…", self.selected.len()),
                        format!("Relire les {} moments sélectionnés…", self.selected.len()),
                    )
                    .into(),
                Reader::review_follow_up_moments,
                cx,
            ));
        }
        let mut index = 0usize;
        for meeting in &self.meetings {
            view = view.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_lg().child(meeting.title.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(crate::appearance::colors(cx).muted)
                            .child(meeting_identity(
                                &meeting.id,
                                meeting.started_at_utc.as_deref(),
                                &meeting.path,
                                locale,
                            )),
                    ),
            );
            for entry in &meeting.moments {
                let moment = &entry.moment;
                let name = match (moment.kind.as_str(), moment.completed()) {
                    ("Action", true) => locale.pick("Completed action", "Action terminée"),
                    ("Action", false) => locale.pick("Open action", "Action à faire"),
                    ("Decision", _) => locale.pick("Decision", "Décision"),
                    ("Question", _) => locale.pick("Question", "Question"),
                    ("Bookmark", _) => locale.pick("Bookmark", "Repère"),
                    _ => locale.pick("Moment", "Moment"),
                };
                let at = moment.elapsed_ms;
                let owner = moment
                    .owner()
                    .map(|name| format!(" · {name}"))
                    .unwrap_or_default();
                let path = meeting.path.clone();
                let selected_path = meeting.path.clone();
                let moment_id = moment.id.clone();
                let selected = self
                    .selected
                    .contains(&(selected_path.clone(), moment_id.clone()));
                view = view.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .child(crate::controls::checkbox(
                            ("follow-up-select", index),
                            locale.pick(
                                format!("Include {} · {}", meeting.title, elapsed_stamp(at)),
                                format!("Inclure {} · {}", meeting.title, elapsed_stamp(at)),
                            ),
                            selected,
                            move |reader, cx| {
                                reader.toggle_follow_up_moment(
                                    selected_path.clone(),
                                    moment_id.clone(),
                                    cx,
                                )
                            },
                            cx,
                        ))
                        .child(button(
                            ("follow-up-source", index),
                            format!("{} · {name}{owner}", elapsed_stamp(at)),
                            move |r, cx| r.open_tool_session_at(path.clone(), None, Some(at), cx),
                            cx,
                        ))
                        .child(moment.text.clone()),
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

    fn render_review(
        &self,
        view: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Reader>,
    ) -> gpui::Stateful<gpui::Div> {
        let locale = language(cx);
        let palette = crate::appearance::colors(cx);
        let heading = locale.pick("Review selected moments", "Relire les moments sélectionnés");
        let mut content = div()
            .id("follow-up-reviewed-clips")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .overflow_y_scroll()
            .child(
                div()
                    .id("follow-up-review-heading")
                    .role(gpui::Role::Heading)
                    .aria_level(3)
                    .aria_label(heading)
                    .child(heading),
            );
        let mut index = 0usize;
        let reviewed = self.review_clips.as_deref().unwrap_or_default();
        let mut current_meeting = None::<PathBuf>;
        for clip_data in reviewed {
            if current_meeting.as_deref() != Some(clip_data.session_path()) {
                current_meeting = Some(clip_data.session_path().to_path_buf());
                content = content.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_lg().child(clip_data.title().to_owned()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(crate::appearance::colors(cx).muted)
                                .child(meeting_identity(
                                    clip_data.session_id(),
                                    clip_data.started_at_utc(),
                                    clip_data.session_path(),
                                    locale,
                                )),
                        ),
                );
            }
            let mut clip = div()
                .id(("follow-up-reviewed-moment", index))
                .role(gpui::Role::Group)
                .aria_label(format!(
                    "{} · {}",
                    clip_data.title(),
                    meeting_identity(
                        clip_data.session_id(),
                        clip_data.started_at_utc(),
                        clip_data.session_path(),
                        locale,
                    )
                ))
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(crate::appearance::colors(cx).border)
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(format!(
                            "{} · {}",
                            elapsed_stamp(clip_data.elapsed_ms()),
                            clip_data.kind()
                        )),
                )
                .child(div().text_sm().child(clip_data.text().to_owned()));
            let (from_ms, to_ms) = clip_data.context_bounds();
            let mut context = div().flex().flex_col().gap_1().child(
                div()
                    .text_xs()
                    .text_color(crate::appearance::colors(cx).muted)
                    .child(locale.pick(
                        format!(
                            "Transcript context · {}–{}",
                            elapsed_stamp(from_ms),
                            elapsed_stamp(to_ms)
                        ),
                        format!(
                            "Contexte de transcription · {}–{}",
                            elapsed_stamp(from_ms),
                            elapsed_stamp(to_ms)
                        ),
                    )),
            );
            if clip_data.transcript().is_empty() {
                context = context.child(div().text_sm().child(locale.pick(
                    "No transcript lines are available around this moment.",
                    "Aucune ligne de transcription n’est disponible autour de ce moment.",
                )));
            } else {
                context = context.children(clip_data.transcript().iter().map(|line| {
                    div()
                        .text_sm()
                        .text_color(crate::appearance::colors(cx).muted)
                        .child(format!(
                            "{} · {}: {}",
                            elapsed_stamp(line.elapsed_ms()),
                            line.speaker(),
                            line.text()
                        ))
                }));
            }
            clip = clip.child(context);
            content = content.child(clip);
            index += 1;
        }
        let mut footer = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .items_start()
            .gap_2()
            .pt_3()
            .border_t_1()
            .border_color(palette.border)
            .child(div().text_xs().text_color(palette.muted).child(locale.pick(
                "Your private notepad stays in the notebook.",
                "Votre bloc-notes privé reste dans le carnet.",
            )));
        if self.audio_available {
            footer = footer.child(crate::controls::switch(
                "follow-up-include-audio",
                locale.pick(
                    "Include microphone and meeting clips (ZIP)",
                    "Inclure les extraits du micro et de la réunion (ZIP)",
                ),
                self.include_audio,
                Reader::set_follow_up_audio,
                cx,
            ));
        }
        if self.export_job.is_some() {
            let progress = locale.pick(
                "Preparing the reviewed clips…",
                "Préparation des extraits relus…",
            );
            footer = footer.child(
                div()
                    .id("follow-up-export-progress")
                    .role(gpui::Role::Status)
                    .aria_label(progress)
                    .child(progress),
            );
        } else if !self.export_message.is_empty() {
            footer = footer.child(
                div()
                    .id("follow-up-export-message")
                    .role(gpui::Role::Status)
                    .aria_label(self.export_message.clone())
                    .child(self.export_message.clone()),
            );
        }
        view.child(content).child(
            footer.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        crate::workspace::primary(
                            "follow-up-save-clips",
                            locale
                                .pick("Export reviewed clips…", "Exporter les extraits relus…")
                                .into(),
                            Reader::export_follow_up_moments,
                            cx,
                        )
                        .disabled(self.export_job.is_some()),
                    )
                    .child(button(
                        "follow-up-back-to-moments",
                        locale.pick("Back to moments", "Retour aux moments").into(),
                        Reader::close_follow_up_review,
                        cx,
                    )),
            ),
        )
    }
}

fn meeting_identity(
    session_id: &str,
    started_at_utc: Option<&str>,
    session_path: &std::path::Path,
    locale: crate::appearance::Language,
) -> String {
    let date = started_at_utc
        .and_then(|date| date.get(..10))
        .map(str::to_owned);
    let short_id = session_id.chars().take(12).collect::<String>();
    let distinct_folder = session_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| *name != session_id)
        .map(|name| format!(" · {name}"))
        .unwrap_or_default();
    match date {
        Some(date) => locale.pick(
            format!("{date} UTC · meeting {short_id}{distinct_folder}"),
            format!("{date} UTC · réunion {short_id}{distinct_folder}"),
        ),
        None => locale.pick(
            format!("Meeting {short_id}{distinct_folder}"),
            format!("Réunion {short_id}{distinct_folder}"),
        ),
    }
}

impl Reader {
    fn follow_up_mut(&mut self) -> Option<&mut FollowUp> {
        let Some(LibraryTools::Collections(tool)) = &mut self.tools else {
            return None;
        };
        let Some(CollectionEdit::FollowUp(view)) = &mut tool.edit else {
            return None;
        };
        Some(view)
    }

    fn toggle_follow_up_moment(
        &mut self,
        session_path: PathBuf,
        moment_id: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.follow_up_mut() {
            if view.export_job.is_some() {
                return;
            }
            let key = (session_path, moment_id);
            if !view.selected.remove(&key) {
                view.selected.insert(key);
            }
            view.review_job = None;
            view.review_clips = None;
            view.review_error.clear();
            view.audio_available = false;
            view.include_audio = false;
            view.export_message.clear();
            cx.notify();
        }
    }

    fn review_follow_up_moments(&mut self, cx: &mut Context<Self>) {
        let Some(LibraryTools::Collections(tool)) = &mut self.tools else {
            return;
        };
        let Some(CollectionEdit::FollowUp(view)) = &mut tool.edit else {
            return;
        };
        if view.review_job.is_some() || view.export_job.is_some() || view.selected.is_empty() {
            return;
        }
        let selection = view
            .meetings
            .iter()
            .flat_map(|meeting| {
                meeting.moments.iter().filter_map(|entry| {
                    view.selected
                        .contains(&(meeting.path.clone(), entry.moment.id.clone()))
                        .then(|| MomentSelection {
                            session: meeting.path.clone(),
                            moment_id: entry.moment.id.clone(),
                        })
                })
            })
            .collect::<Vec<_>>();
        let job = uuid::Uuid::new_v4();
        view.review_job = Some(job);
        view.review_error.clear();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    let clips = prepare_moment_selection(
                        &selection,
                        &std::sync::atomic::AtomicBool::new(false),
                    )?;
                    let audio_available = super::clip_audio::available(&clips);
                    Ok::<_, std::io::Error>((clips, audio_available))
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let locale = language(cx);
                if let Some(view) = reader.follow_up_mut() {
                    if view.review_job != Some(job) {
                        return;
                    }
                    view.review_job = None;
                    match result {
                        Ok((clips, audio_available)) => {
                            view.review_clips = Some(clips);
                            view.audio_available = audio_available;
                        }
                        Err(error) => {
                            view.review_error = locale.pick(
                                format!("Could not prepare the selected moments. {error}"),
                                format!("Impossible de préparer les moments sélectionnés. {error}"),
                            );
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn close_follow_up_review(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.follow_up_mut() {
            if view.export_job.is_some() {
                return;
            }
            view.review_job = None;
            view.review_clips = None;
            view.audio_available = false;
            view.include_audio = false;
            view.review_error.clear();
            cx.notify();
        }
    }

    fn set_follow_up_audio(&mut self, checked: bool, cx: &mut Context<Self>) {
        if let Some(view) = self.follow_up_mut()
            && view.export_job.is_none()
        {
            view.include_audio = checked;
            cx.notify();
        }
    }

    fn export_follow_up_moments(&mut self, cx: &mut Context<Self>) {
        let Some(LibraryTools::Collections(tool)) = &mut self.tools else {
            return;
        };
        let Some(CollectionEdit::FollowUp(view)) = &mut tool.edit else {
            return;
        };
        if view.export_job.is_some() {
            return;
        }
        let Some(clips) = view.review_clips.clone() else {
            return;
        };
        let include_audio = view.include_audio && view.audio_available;
        let job = uuid::Uuid::new_v4();
        view.export_job = Some(job);
        view.export_message.clear();
        let start_directory = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let filename = if include_audio {
            "meeting-moments.zip"
        } else {
            "meeting-moments.md"
        };
        let picked = cx.prompt_for_new_path(&start_directory, Some(filename));
        cx.spawn(async move |reader, cx| {
            let result = match picked.await {
                Ok(Ok(Some(path))) => {
                    cx.background_spawn(async move {
                        let cancelled = std::sync::atomic::AtomicBool::new(false);
                        let result = if include_audio {
                            super::clip_audio::export(&clips, &path, &cancelled)
                        } else {
                            export_prepared_moment_clips(&clips, &path, &cancelled)
                        };
                        result.map(|()| path)
                    })
                    .await
                }
                Ok(Ok(None)) => Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Export cancelled.",
                )),
                Ok(Err(error)) => Err(std::io::Error::other(error.to_string())),
                Err(error) => Err(std::io::Error::other(error.to_string())),
            };
            _ = reader.update(cx, |reader, cx| {
                let locale = language(cx);
                if let Some(view) = reader.follow_up_mut() {
                    if view.export_job != Some(job) {
                        return;
                    }
                    view.export_job = None;
                    view.export_message = match result {
                        Ok(path) => locale.pick(
                            format!("Reviewed clips exported to {}.", path.display()),
                            format!("Extraits relus exportés vers {}.", path.display()),
                        ),
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => locale
                            .pick("Export cancelled.", "Exportation annulée.")
                            .into(),
                        Err(error) => locale.pick(
                            format!("Could not export the selected clips. {error}"),
                            format!("Impossible d’exporter les extraits sélectionnés. {error}"),
                        ),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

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
