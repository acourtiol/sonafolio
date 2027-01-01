use crate::{
    Reader,
    appearance::{Language, language},
    button,
    speakers::speaker_label,
    text_entry::TextEntry,
    timestamp,
    workspace::{MediaIcon, labeled_media_action},
};
use chrono::{DateTime, FixedOffset};
use gpui::{
    ClipboardItem, Context, Entity, Focusable, Role, Subscription, Window, div, prelude::*,
};
use sonafolio_notebook::{Notebook, TranscriptRow};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct TranscriptTools {
    find: Option<Find>,
    hints: Vec<sonafolio_notebook::vocabulary::SpellingHint>,
    prompt_terms: Vec<String>,
    clipboard_rows: Option<BTreeSet<usize>>,
    anchor: Option<usize>,
}

struct Find {
    input: Entity<TextEntry>,
    needs_focus: bool,
    query: String,
    matches: Vec<usize>,
    current: Option<usize>,
    _observe_input: Subscription,
}

impl TranscriptTools {
    pub(super) fn spelling_suggestion(
        &self,
        row: &TranscriptRow,
        locale: Language,
    ) -> Option<(String, String)> {
        if row.marker || row.split || row.insertion_id.is_some() || row.original_text.is_some() {
            return None;
        }
        self.hints
            .iter()
            .find_map(|hint| {
                let range = hint.suggestion(&row.text)?;
                let label = locale.message(
                    "correction-proposal",
                    &[
                        ("heard", row.text[range.clone()].to_owned()),
                        ("correct", hint.preferred.to_owned()),
                    ],
                );
                let mut text = row.text.clone();
                text.replace_range(range, &hint.preferred);
                Some((label, text))
            })
            .or_else(|| {
                let (range, preferred) = sonafolio_notebook::vocabulary::prompt_term_suggestion(
                    &row.text,
                    &self.prompt_terms,
                )?;
                let label = locale.message(
                    "correction-proposal",
                    &[
                        ("heard", row.text[range.clone()].to_owned()),
                        ("correct", preferred.to_owned()),
                    ],
                );
                let mut text = row.text.clone();
                text.replace_range(range, &preferred);
                Some((label, text))
            })
    }

    pub(crate) fn search_term(&self) -> &str {
        self.find.as_ref().map_or("", |find| find.query.trim())
    }

    pub(super) fn selected(&self, index: usize) -> bool {
        self.clipboard_rows
            .as_ref()
            .is_some_and(|rows| rows.contains(&index))
    }

    pub(super) fn find_match(&self, index: usize) -> bool {
        self.find
            .as_ref()
            .is_some_and(|find| find.matches.binary_search(&index).is_ok())
    }
}

impl Reader {
    pub(super) fn focus_transcript_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = self
            .transcript_tools
            .find
            .as_mut()
            .filter(|find| find.needs_focus)
        {
            find.needs_focus = false;
            window.focus(&find.input.focus_handle(cx), cx);
        }
    }

    pub(crate) fn load_spelling_hints(&mut self, cx: &mut Context<Self>) {
        if self.local_path.is_none() {
            return;
        }
        let Some(book) = &self.notebook else { return };
        let Some(session) = self.local_path.clone() else {
            return;
        };
        let session_for_check = session.clone();
        let matter_ids = book.matter_ids.clone();
        self.transcript_tools.hints.clear();
        self.transcript_tools.prompt_terms.clear();
        cx.spawn(async move |reader, cx| {
            let (hints, prompt_terms) = cx
                .background_spawn(async move {
                    let hints = sonafolio_notebook::vocabulary::store::VocabularyStore::local()
                        .and_then(|store| store.spelling_hints())
                        .unwrap_or_default();
                    let prompt_terms = sonafolio_notebook::vocabulary::prompt_terms_for_session(
                        &session,
                        &matter_ids,
                    );
                    (hints, prompt_terms)
                })
                .await;
            _ = reader.update(cx, |r, c| {
                if r.local_path.as_ref() != Some(&session_for_check) {
                    return;
                }
                r.transcript_tools.hints = hints;
                r.transcript_tools.prompt_terms = prompt_terms;
                c.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_transcript_tools(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let can_copy = self.notebook.as_ref().is_some_and(|book| {
            let quotable = |index| {
                book.transcript
                    .get(index)
                    .is_some_and(|row: &TranscriptRow| !row.marker)
            };
            self.transcript_tools.clipboard_rows.as_ref().map_or_else(
                || quotable(self.selected),
                |rows| rows.iter().copied().any(quotable),
            )
        });
        let mut actions = div().flex().flex_wrap().gap_2().items_center();
        if let Some(book) = &self.notebook
            && !book.audio.is_empty()
        {
            let playing = self.playback.as_ref().is_some_and(|p| p.is_playing());
            actions = actions.child(labeled_media_action(
                "transcript-play",
                if playing {
                    locale.text("pause-audio")
                } else {
                    locale.text("play-audio")
                },
                MediaIcon::playback(playing),
                Reader::toggle_playback,
                cx,
            ));
        }
        if self.transcript_tools.find.is_none() {
            actions = actions.child(button(
                "find-in-transcript",
                locale.text("find").into(),
                Reader::open_transcript_find,
                cx,
            ));
        }
        if self.local_path.is_some() {
            actions = actions.child(button(
                "transcript-correct-spelling",
                locale.text("quick-correct").into(),
                Reader::open_meeting_spelling,
                cx,
            ));
            if !self.transcript_options
                && self
                    .notebook
                    .as_ref()
                    .and_then(|b| b.transcript.get(self.selected))
                    .is_some_and(|r| !r.marker)
            {
                actions = actions.child(button(
                    "edit-current-line",
                    locale.text("edit-selected-line").into(),
                    Reader::edit_correction,
                    cx,
                ));
            }
        }
        if can_copy && self.transcript_options {
            actions = actions
                .child(button(
                    "copy-transcript-selection",
                    locale.text("copy-text").into(),
                    |reader, cx| reader.copy_transcript(false, cx),
                    cx,
                ))
                .child(button(
                    "cite-transcript-selection",
                    locale.text("copy-with-citation").into(),
                    |reader, cx| reader.copy_transcript(true, cx),
                    cx,
                ));
        }
        actions = actions.child(button(
            "transcript-options",
            if self.transcript_options {
                locale.text("fewer-tools")
            } else {
                locale.text("more-tools")
            }
            .into(),
            |r, c| {
                r.transcript_options = !r.transcript_options;
                c.notify();
            },
            cx,
        ));
        let mut panel = div().flex().flex_col().gap_2().child(actions);
        if let Some(find) = &self.transcript_tools.find {
            let mut field = div()
                .key_context("TranscriptFind")
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().min_w_0().flex_1().child(find.input.clone()))
                .child(button(
                    "previous-transcript-match",
                    locale.text("previous-match").into(),
                    |reader, cx| reader.find_transcript(true, cx),
                    cx,
                ))
                .child(button(
                    "next-transcript-match",
                    locale.text("next-match").into(),
                    |reader, cx| reader.find_transcript(false, cx),
                    cx,
                ))
                .child(button(
                    "close-transcript-find",
                    locale.text("close-find").into(),
                    |reader, cx| reader.close_transcript_find(cx),
                    cx,
                ));
            if !find.query.is_empty() {
                let count = find.matches.len();
                let label = match find.current {
                    Some(index) => locale.message(
                        "match-of",
                        &[
                            ("value1", (index + 1).to_string()),
                            ("count", (count).to_string()),
                        ],
                    ),
                    None => locale.text("no-matches").into(),
                };
                field = field.child(
                    div()
                        .id("transcript-find-status")
                        .role(Role::Status)
                        .aria_label(label.clone())
                        .text_sm()
                        .child(label),
                );
            }
            panel = panel.child(field);
        }
        panel
    }

    pub(super) fn open_transcript_find(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.notebook.is_none() || self.editing_notebook_dialog() {
            return;
        }
        if let Some(find) = &mut self.transcript_tools.find {
            find.needs_focus = true;
        } else {
            let input = cx.new(|cx| {
                TextEntry::with_value(cx.focus_handle(), language(cx).text("find-text"), "")
            });
            let observe = cx.observe(&input, |reader, _, cx| {
                if reader.refresh_find(cx) {
                    reader.find_transcript(false, cx);
                }
            });
            self.transcript_tools.find = Some(Find {
                input,
                needs_focus: true,
                query: String::new(),
                matches: Vec::new(),
                current: None,
                _observe_input: observe,
            });
        }
        cx.notify();
    }

    pub(super) fn close_transcript_find(&mut self, cx: &mut Context<Self>) {
        if self.transcript_tools.find.take().is_some() {
            cx.notify();
        }
    }

    fn refresh_find(&mut self, cx: &Context<Self>) -> bool {
        let (Some(book), Some(find)) = (&self.notebook, &mut self.transcript_tools.find) else {
            return false;
        };
        let query = find.input.read(cx).value().trim().to_lowercase();
        if query == find.query {
            return false;
        }
        find.matches = matching_rows(&book.transcript, &query);
        find.query = query;
        find.current = None;
        true
    }

    pub(super) fn refresh_transcript_selection(&mut self, cx: &Context<Self>) {
        self.transcript_tools.anchor = Some(self.selected);
        self.transcript_tools.clipboard_rows = None;
        if let Some(find) = &mut self.transcript_tools.find {
            find.query.clear();
            self.refresh_find(cx);
        }
    }

    pub(super) fn find_transcript(&mut self, previous: bool, cx: &mut Context<Self>) {
        self.refresh_find(cx);
        let Some(find) = &mut self.transcript_tools.find else {
            return;
        };
        let count = find.matches.len();
        find.current = next_result(find.current, count, previous);
        if let Some(index) = find.current.and_then(|hit| find.matches.get(hit)).copied() {
            self.transcript_tools.clipboard_rows = None;
            self.transcript_tools.anchor = Some(index);
            self.select(index, cx);
        }
        cx.notify();
    }

    pub(super) fn click_transcript(
        &mut self,
        index: usize,
        extend: bool,
        toggle: bool,
        cx: &mut Context<Self>,
    ) {
        let selection = &mut self.transcript_tools;
        if extend {
            let anchor = *selection.anchor.get_or_insert(self.selected);
            selection.clipboard_rows = Some((anchor.min(index)..=anchor.max(index)).collect());
        } else if toggle {
            let rows = selection
                .clipboard_rows
                .get_or_insert_with(|| BTreeSet::from([self.selected]));
            if !rows.remove(&index) {
                rows.insert(index);
            }
            selection.anchor = Some(index);
        } else {
            selection.clipboard_rows = None;
            selection.anchor = Some(index);
        }
        self.select(index, cx);
        cx.notify();
    }

    pub(super) fn copy_transcript(&mut self, with_citations: bool, cx: &mut Context<Self>) {
        let Some(book) = &self.notebook else { return };
        let locale = language(cx);
        let indexes = self.transcript_tools.clipboard_rows.as_ref().map_or_else(
            || vec![self.selected],
            |rows| rows.iter().copied().collect(),
        );
        let chunks = indexes
            .into_iter()
            .filter_map(|index| book.transcript.get(index))
            .filter(|row| !row.marker)
            .map(|row| {
                if with_citations {
                    citation(book, row, locale)
                } else {
                    row.text.clone()
                }
            })
            .collect::<Vec<_>>();
        if chunks.is_empty() {
            return;
        }
        let line = if cfg!(windows) { "\r\n" } else { "\n" };
        let separator = if with_citations {
            line.repeat(2)
        } else {
            line.to_owned()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(chunks.join(&separator)));
        self.status = if with_citations {
            locale.text("copied-with-citation")
        } else {
            locale.text("transcript-text-copied")
        }
        .into();
        cx.notify();
    }
}

fn matching_rows(rows: &[TranscriptRow], query: &str) -> Vec<usize> {
    if query.is_empty() {
        return Vec::new();
    }
    rows.iter()
        .enumerate()
        .filter_map(|(index, row)| row.text.to_lowercase().contains(query).then_some(index))
        .collect()
}

fn next_result(current: Option<usize>, count: usize, previous: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(match (current, previous) {
        (None | Some(0), true) => count - 1,
        (Some(index), true) => index - 1,
        (Some(index), false) => (index + 1) % count,
        (None, false) => 0,
    })
}

fn citation(book: &Notebook, row: &TranscriptRow, locale: Language) -> String {
    let speaker = speaker_label(row, locale);
    let date = book
        .started_at_utc
        .as_deref()
        .and_then(|start| DateTime::parse_from_rfc3339(start).ok())
        .map(|start| {
            let local = book
                .utc_offset_minutes
                .checked_mul(60)
                .and_then(FixedOffset::east_opt)
                .map_or(start, |offset| start.with_timezone(&offset));
            let date = local.format("%Y-%m-%d");
            locale.message("transcript-tools-value", &[("date", (date).to_string())])
        })
        .unwrap_or_default();
    let version = &book.active_version;
    let version = locale.message("transcript", &[("version", (version).to_string())]);
    let author = if speaker.is_empty() {
        String::new()
    } else {
        format!("{speaker}, ")
    };
    format!(
        "\"{}\" - {author}{}, {}{date} ({version})",
        row.text,
        timestamp(row.start_ms),
        book.title
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_wraps_only_in_the_current_match_set() {
        assert_eq!(next_result(None, 0, false), None);
        assert_eq!(next_result(None, 3, false), Some(0));
        assert_eq!(next_result(None, 3, true), Some(2));
        assert_eq!(next_result(Some(2), 3, false), Some(0));
        assert_eq!(next_result(Some(0), 3, true), Some(2));
    }
}
