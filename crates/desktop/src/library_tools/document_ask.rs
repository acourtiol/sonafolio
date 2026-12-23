use super::{LibraryTools, SearchTool, button};
use crate::{Reader, appearance::language, runtime_setup::AssistantTask, text_entry::TextEntry};
use gpui::{AppContext, Context, Entity, Role, Subscription, div, prelude::*};
use sonafolio_assistant::{TranscriptLine, calibration, live};
use sonafolio_notebook::document_import::{self, DocumentMatch};
use std::sync::atomic::Ordering;

const MAX_PAGES: usize = 6;
const MAX_EXCERPT_BYTES: usize = 400;

#[derive(Clone)]
struct Page {
    id: String,
    number: u32,
    title: String,
}

impl Page {
    fn label(&self, cx: &Context<Reader>) -> String {
        language(cx).message(
            "document-page-label",
            &[
                ("name", self.title.clone()),
                ("page", self.number.to_string()),
            ],
        )
    }

    fn matches(&self, id: &str, number: u32) -> bool {
        self.id == id && self.number == number
    }
}

pub(super) struct Ask {
    question: Entity<TextEntry>,
    _observe_question: Subscription,
    selected: Vec<Page>,
    answer: Vec<live::Item>,
    busy: bool,
    message: String,
    generation: u64,
}

impl Ask {
    pub(super) fn new(cx: &mut Context<Reader>) -> Self {
        let question =
            cx.new(|cx| TextEntry::localized(cx.focus_handle(), "document-ask-question"));
        let observe = cx.observe(&question, |reader, _, cx| {
            if let Some(LibraryTools::Search(tool)) = &mut reader.tools {
                clear_answer(tool);
                cx.notify();
            }
        });
        Self {
            question,
            _observe_question: observe,
            selected: Vec::new(),
            answer: Vec::new(),
            busy: false,
            message: String::new(),
            generation: 0,
        }
    }

    pub(super) fn has_selected_pages(&self) -> bool {
        !self.selected.is_empty()
    }
}

fn clear_answer(tool: &mut SearchTool) {
    tool.document_ask.answer.clear();
    tool.document_ask.message.clear();
    tool.document_ask.generation = tool.document_ask.generation.wrapping_add(1);
    tool.document_ask_job.take();
    tool.document_ask.busy = false;
}

fn page_for_anchor(selected: &[Page], at_ms: Option<u64>) -> Option<&Page> {
    let index = usize::try_from(at_ms?.checked_sub(1)?).ok()?;
    selected.get(index)
}

fn page_excerpts(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        text = text.trim_start();
        if text.is_empty() {
            return None;
        }
        let limit = text.floor_char_boundary(text.len().min(MAX_EXCERPT_BYTES));
        let end = if limit < text.len() {
            text[..limit]
                .rfind(char::is_whitespace)
                .filter(|space| *space >= MAX_EXCERPT_BYTES / 2)
                .unwrap_or(limit)
        } else {
            limit
        };
        let (excerpt, rest) = text.split_at(end);
        text = rest;
        Some(excerpt.trim_end())
    })
}

pub(super) fn document_hit(
    tool: &SearchTool,
    index: usize,
    hit: &DocumentMatch,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let page = Page {
        id: hit.document_id.clone(),
        number: hit.page_number,
        title: hit.title.clone(),
    };
    let title = page.label(cx);
    let heading = title.clone();
    let open_page = page.clone();
    let selected = tool
        .document_ask
        .selected
        .iter()
        .any(|item| item.matches(&page.id, page.number));
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(button(
                    ("document-open-hit", index),
                    title.clone(),
                    move |reader, cx| {
                        reader.open_search_document_page(
                            open_page.id.clone(),
                            open_page.number,
                            heading.clone(),
                            cx,
                        )
                    },
                    cx,
                ))
                .child(crate::controls::checkbox(
                    ("document-hit", index),
                    language(cx).message("document-ask-select-page", &[("title", title)]),
                    selected,
                    move |reader, cx| {
                        if let Some(LibraryTools::Search(tool)) = &mut reader.tools {
                            if let Some(at) = tool
                                .document_ask
                                .selected
                                .iter()
                                .position(|item| item.matches(&page.id, page.number))
                            {
                                tool.document_ask.selected.remove(at);
                            } else if tool.document_ask.selected.len() < MAX_PAGES {
                                tool.document_ask.selected.push(page.clone());
                            } else {
                                tool.document_ask.message =
                                    language(cx).text("document-ask-select-up-to-six").into();
                                cx.notify();
                                return;
                            }
                            clear_answer(tool);
                            cx.notify();
                        }
                    },
                    cx,
                )),
        )
        .child(div().text_sm().child(hit.text.clone()))
}

pub(super) fn render(tool: &SearchTool, cx: &mut Context<Reader>) -> impl IntoElement {
    let locale = language(cx);
    let ask = &tool.document_ask;
    let mut panel = div()
        .id("document-ask")
        .flex()
        .flex_col()
        .gap_2()
        .mt_3()
        .pt_3()
        .border_t_1()
        .border_color(crate::appearance::colors(cx).border)
        .child(
            div()
                .id("document-ask-heading")
                .role(Role::Heading)
                .aria_level(3)
                .text_size(gpui::px(16.))
                .line_height(gpui::px(22.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(locale.text("document-ask-heading")),
        )
        .child(
            div()
                .text_sm()
                .child(locale.text("document-ask-local-only")),
        );
    if ask.has_selected_pages() {
        let mut selected = div().flex().flex_wrap().gap_2();
        for (index, page) in ask.selected.iter().enumerate() {
            let page = page.clone();
            selected = selected.child(button(
                ("remove-page-from-ask", index),
                locale.message("document-ask-remove-page", &[("title", page.label(cx))]),
                move |reader, cx| {
                    if let Some(LibraryTools::Search(tool)) = &mut reader.tools {
                        tool.document_ask
                            .selected
                            .retain(|item| !item.matches(&page.id, page.number));
                        clear_answer(tool);
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        panel = panel
            .child(selected)
            .child(
                div()
                    .key_context("SelectedDocumentQuestion")
                    .child(ask.question.clone()),
            )
            .when(!ask.busy, |div| {
                div.child(button(
                    "document-ask-run",
                    locale.text("document-ask-button").into(),
                    Reader::ask_selected_document_pages,
                    cx,
                ))
            });
    }
    if ask.busy || !ask.message.is_empty() {
        let message = if ask.busy {
            locale.text("document-ask-working").to_owned()
        } else {
            ask.message.clone()
        };
        panel = panel.child(
            div()
                .id("document-ask-status")
                .role(Role::Status)
                .child(message),
        );
    }
    for (index, item) in ask.answer.iter().enumerate() {
        let Some(page) = page_for_anchor(&ask.selected, item.at_ms).cloned() else {
            continue;
        };
        let title = page.label(cx);
        let heading = title.clone();
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(item.text.clone())
                .child(button(
                    ("document-ask-citation", index),
                    title,
                    move |reader, cx| {
                        reader.open_search_document_page(
                            page.id.clone(),
                            page.number,
                            heading.clone(),
                            cx,
                        )
                    },
                    cx,
                )),
        );
    }
    panel
}

impl Reader {
    pub(crate) fn ask_selected_document_pages(&mut self, cx: &mut Context<Self>) {
        let Some(LibraryTools::Search(tool)) = &mut self.tools else {
            return;
        };
        if tool.document_ask.busy || !tool.document_ask.has_selected_pages() {
            return;
        }
        let locale = language(cx);
        let engine = self
            .assistant
            .enabled
            .then(|| self.local_setup.full_assistant(AssistantTask::Question))
            .flatten();
        let Some(engine) = engine else {
            tool.document_ask.message = locale.text("set-up-the-local-assistant-first").into();
            cx.notify();
            return;
        };
        let question = tool
            .document_ask
            .question
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if question.is_empty() || question.len() > 900 {
            tool.document_ask.message = locale.text("document-ask-question-limit").into();
            cx.notify();
            return;
        }

        clear_answer(tool);
        let root = tool.root.clone();
        let selected = tool.document_ask.selected.clone();
        let generation = tool.document_ask.generation;
        let question_id = tool.document_ask.question.entity_id();
        let (handle, ticket) = self.assistant_queue.request();
        tool.document_ask.busy = true;
        tool.document_ask_job = Some(handle);
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = ticket
                .run(
                    &reader,
                    cx,
                    |_| {},
                    move |cancel| {
                        let mut transcript = Vec::new();
                        for (offset, page) in selected.iter().enumerate() {
                            if cancel.load(Ordering::Acquire) {
                                return Err(sonafolio_assistant::SummaryError::Cancelled);
                            }
                            let text =
                                document_import::read_document_page(&root, &page.id, page.number)
                                    .map_err(|error| {
                                    sonafolio_assistant::SummaryError::Invalid(error.to_string())
                                })?;
                            let title_end =
                                page.title.floor_char_boundary(page.title.len().min(80));
                            let title = &page.title[..title_end];
                            transcript.extend(page_excerpts(&text).map(|excerpt| TranscriptLine {
                                at_ms: (offset + 1) as u64,
                                speaker: String::new(),
                                text: format!("{title}, page {}\n{excerpt}", page.number),
                                marker: false,
                            }));
                        }
                        live::generate(
                            live::Request {
                                transcript: &transcript,
                                prior: &[],
                                question: Some(&question),
                                language: None,
                                model: &engine.model,
                                sha256: engine.sha256,
                                context: calibration::CONTEXT,
                            },
                            &engine.runtime,
                            cancel,
                        )
                    },
                )
                .await;
            let _ = reader.update(cx, |reader, cx| {
                let Some(LibraryTools::Search(tool)) = &mut reader.tools else {
                    return;
                };
                if tool.document_ask.question.entity_id() != question_id
                    || tool.document_ask.generation != generation
                {
                    return;
                }
                tool.document_ask_job.take();
                tool.document_ask.busy = false;
                let locale = language(cx);
                match result {
                    Ok(output) if output.items.is_empty() => {
                        tool.document_ask.message = locale.text("document-ask-no-evidence").into();
                    }
                    Ok(output) => tool.document_ask.answer = output.items,
                    Err(error) => {
                        tool.document_ask.message =
                            locale.message("document-ask-failed", &[("error", error.to_string())]);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_anchors_map_only_to_selected_pages() {
        let pages = [
            Page {
                id: "doc-a".into(),
                number: 3,
                title: "A".into(),
            },
            Page {
                id: "doc-b".into(),
                number: 8,
                title: "B".into(),
            },
        ];
        assert!(
            page_for_anchor(&pages, Some(1))
                .unwrap()
                .matches("doc-a", 3)
        );
        assert!(
            page_for_anchor(&pages, Some(2))
                .unwrap()
                .matches("doc-b", 8)
        );
        assert!(page_for_anchor(&pages, Some(0)).is_none());
        assert!(page_for_anchor(&pages, Some(3)).is_none());
        assert!(page_for_anchor(&pages, None).is_none());
    }

    #[test]
    fn excerpts_cover_late_page_text_and_respect_utf8_and_model_limit() {
        let text = format!(
            "{}\\nThe exact approval date is December 12.",
            "é".repeat(900)
        );
        let excerpts: Vec<_> = page_excerpts(&text).collect();
        assert!(excerpts.len() > 2);
        assert!(
            excerpts
                .iter()
                .all(|excerpt| excerpt.len() <= MAX_EXCERPT_BYTES)
        );
        assert!(excerpts.last().unwrap().ends_with("December 12."));
        assert_eq!(
            excerpts.join("").chars().filter(|ch| *ch == 'é').count(),
            900
        );
    }
}
