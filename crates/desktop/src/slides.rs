use super::{Reader, button, timestamp};
use crate::appearance::colors;
use crate::appearance::language;
use gpui::{Context, ObjectFit, Role, div, img, prelude::*, px};
use localscribe_notebook::Notebook;

impl Reader {
    pub(super) fn slide_controls(
        &self,
        book: &Notebook,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut section = div().flex().flex_col().gap_2();
        if book.slides.is_empty() {
            return section;
        }
        let Some((index, slide)) = self
            .slide_index
            .and_then(|index| book.slides.get(index).map(|slide| (index, slide)))
        else {
            return section.child(button(
                "slides-open",
                {
                    let count = book.slides.len();
                    language(cx).pick(
                        format!("Slides ({count})"),
                        format!("Diapositives ({count})"),
                    )
                },
                |reader, cx| {
                    reader.slide_index = Some(0);
                    cx.notify();
                },
                cx,
            ));
        };
        let label = format!(
            "{} · {} · {}{}",
            timestamp(slide.elapsed_ms),
            slide.provider,
            index + 1,
            if slide.pinned {
                language(cx).pick(" · Pinned", " · Épinglée")
            } else {
                ""
            },
        );
        let mut actions = div().flex().flex_wrap().gap_2().items_center().child(
            div()
                .id("current-slide")
                .role(Role::Heading)
                .aria_level(2)
                .aria_label(label.clone())
                .child(label),
        );
        if index > 0 {
            actions = actions.child(button(
                "slide-previous",
                language(cx)
                    .pick("Previous slide", "Diapositive précédente")
                    .into(),
                move |reader, cx| {
                    reader.slide_index = Some(index - 1);
                    cx.notify();
                },
                cx,
            ));
        }
        if index + 1 < book.slides.len() {
            actions = actions.child(button(
                "slide-next",
                language(cx)
                    .pick("Next slide", "Diapositive suivante")
                    .into(),
                move |reader, cx| {
                    reader.slide_index = Some(index + 1);
                    cx.notify();
                },
                cx,
            ));
        }
        let time = slide.elapsed_ms;
        actions = actions
            .child(button(
                "slide-transcript",
                language(cx)
                    .pick("Go to transcript", "Aller à la transcription")
                    .into(),
                move |reader, cx| {
                    if let Some(book) = &reader.notebook {
                        let row = book.transcript.partition_point(|row| row.start_ms < time);
                        reader.select(row.min(book.transcript.len().saturating_sub(1)), cx);
                    }
                },
                cx,
            ))
            .child(button(
                "slides-close",
                language(cx)
                    .pick("Hide slides", "Masquer les diapositives")
                    .into(),
                |reader, cx| {
                    reader.slide_index = None;
                    cx.notify();
                },
                cx,
            ));
        if self.local_path.is_some() {
            actions = actions.child(self.slide_text_action(slide, cx));
        }
        section = section.child(actions).child(
            div().h(px(230.)).bg(colors(cx).surface).child(
                img(slide.path.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            ),
        );
        if let Some(text) = &slide.ocr_text {
            section = section.child(
                div()
                    .id("slide-ocr")
                    .role(Role::Paragraph)
                    .aria_label(text.clone())
                    .max_h(px(72.))
                    .overflow_y_scroll()
                    .child(text.clone()),
            );
        }
        if let Some(notice) = self.slide_text_notice(cx) {
            section = section.child(notice);
        }
        section
    }
}
