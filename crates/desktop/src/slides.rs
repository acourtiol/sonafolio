use super::{Reader, button, timestamp};
use crate::{
    appearance::{colors, language},
    workspace::{DISPLAY, glyph, icon},
};
use gpui::{Context, FontWeight, ObjectFit, Role, div, img, prelude::*, px};
use localscribe_notebook::{Notebook, TranscriptRow};

fn transcript_row_for_time(rows: &[TranscriptRow], at_ms: u64) -> Option<usize> {
    let eligible = |row: &&TranscriptRow| !row.marker && !row.timing_unavailable;
    rows.iter()
        .enumerate()
        .filter(|(_, row)| eligible(row) && row.start_ms <= at_ms && at_ms < row.end_ms)
        .max_by_key(|(index, row)| (row.start_ms, *index))
        .or_else(|| {
            rows.iter()
                .enumerate()
                .filter(|(_, row)| eligible(row) && row.start_ms <= at_ms)
                .max_by_key(|(index, row)| (row.start_ms, *index))
        })
        .map(|(index, _)| index)
}

impl Reader {
    pub(super) fn presentation_gallery(
        &self,
        book: &Notebook,
        side_by_side: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let slides = &book.slides;
        if slides.is_empty() {
            return div()
                .id("presentation-gallery-empty")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .gap_2()
                .child(
                    div()
                        .id("presentation-gallery-empty-heading")
                        .child(language(cx).pick("Presented material", "Contenu présenté")),
                )
                .child(language(cx).pick(
                    "No presentation images were saved during this meeting.",
                    "Aucune image de présentation n’a été enregistrée pendant cette réunion.",
                ));
        }

        let index = self
            .slide_index
            .unwrap_or(0)
            .min(slides.len().saturating_sub(1));
        let slide = &slides[index];
        let count = slides.len();
        let l = language(cx);
        let p = colors(cx);
        let title = l.pick("Presented material", "Contenu présenté");
        let mut frames = div()
            .id("presentation-frame-timeline")
            .flex()
            .flex_wrap()
            .flex_shrink_0()
            .gap_2()
            .max_h(px(120.))
            .overflow_y_scroll();
        for (frame_index, frame) in slides.iter().enumerate() {
            let frame_label = format!(
                "{} · {}{}",
                timestamp(frame.elapsed_ms),
                frame.provider,
                if frame_index == index {
                    language(cx).pick(" · Selected", " · Sélectionnée")
                } else {
                    ""
                }
            );
            let mut frame_button = button(
                ("presentation-frame", frame_index),
                frame_label,
                move |reader, cx| {
                    reader.slide_index = Some(frame_index);
                    cx.notify();
                },
                cx,
            )
            .aria_selected(frame_index == index);
            frame_button = frame_button.border_color(if frame_index == index {
                p.accent
            } else {
                p.border
            });
            frames = frames.child(frame_button);
        }

        let label = format!(
            "{} · {} · {} / {}{}",
            timestamp(slide.elapsed_ms),
            slide.provider,
            index + 1,
            count,
            if slide.pinned {
                language(cx).pick(" · Pinned", " · Épinglée")
            } else {
                ""
            },
        );
        let mut preview = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap_2()
            .when(side_by_side, |s| s.flex_1())
            .when(!side_by_side, |s| s.w_full())
            .child(
                div()
                    .id("presentation-current-image")
                    .role(Role::Image)
                    .aria_label(label.clone())
                    .relative()
                    .w_full()
                    .aspect_ratio(16.0 / 9.0)
                    .max_h(px(460.))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .rounded_lg()
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border)
                    .child(
                        img(slide.path.clone())
                            .absolute()
                            .inset_0()
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    ),
            )
            .child(
                div()
                    .id("presentation-current-frame")
                    .text_sm()
                    .text_color(p.muted)
                    .child(label),
            );
        let time = slide.elapsed_ms;
        if transcript_row_for_time(&book.transcript, time).is_some() {
            preview = preview.child(
                div().flex().flex_wrap().gap_2().child(button(
                    "presentation-transcript",
                    language(cx)
                        .pick(
                            "Open transcript at this moment",
                            "Ouvrir la transcription à ce moment",
                        )
                        .into(),
                    move |reader, cx| {
                        if let Some(book) = &reader.notebook
                            && let Some(row) = transcript_row_for_time(&book.transcript, time)
                        {
                            reader.focus_transcript_row(row, cx);
                        }
                    },
                    cx,
                )),
            );
        }
        let text_heading = l.pick("Recognized text", "Texte reconnu");
        let mut details = div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .when(side_by_side, |s| s.w(px(254.)).flex_shrink_0())
            .when(!side_by_side, |s| s.w_full())
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(p.border)
            .bg(p.surface)
            .child(
                div()
                    .id("presentation-ocr-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(text_heading)
                    .flex()
                    .gap_2()
                    .items_center()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(glyph(icon!("notes"), 17., p.accent))
                    .child(text_heading),
            );
        if let Some(text) = slide.ocr_text.as_deref().filter(|s| !s.trim().is_empty()) {
            details = details.child(
                div()
                    .id("presentation-ocr")
                    .role(Role::Paragraph)
                    .aria_label(text.to_owned())
                    .text_sm()
                    .line_height(px(22.))
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .child(text.to_owned()),
            );
        } else {
            details = details.child(div().text_sm().text_color(p.muted).child(l.pick(
                "No text has been recognized in this frame.",
                "Aucun texte reconnu dans cette image.",
            )));
        }
        if let Some(notice) = self.slide_text_notice(cx) {
            details = details.child(notice);
        }
        if self.local_path.is_some() {
            details = details.child(self.slide_text_action(slide, cx));
        }
        div()
            .id("presentation-gallery")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .id("presentation-gallery-heading")
                            .role(Role::Heading)
                            .aria_level(2)
                            .aria_label(title)
                            .font_family(DISPLAY)
                            .text_size(px(28.))
                            .line_height(px(34.))
                            .child(title),
                    )
                    .when(count > 1, |s| s.child(frames))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap_4()
                            .when(!side_by_side, |s| s.flex_col())
                            .child(preview)
                            .child(details),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::transcript_row_for_time;
    use localscribe_notebook::TranscriptRow;

    fn row(start_ms: u64, end_ms: u64, marker: bool, timing_unavailable: bool) -> TranscriptRow {
        TranscriptRow {
            timing_unavailable,
            seq: 0,
            part_index: 0,
            insertion_id: None,
            speaker_participant_id: None,
            cluster_key: None,
            machine_cluster_key: None,
            pinned: false,
            original_text: None,
            start_ms,
            end_ms,
            source: String::new(),
            label: String::new(),
            text: String::new(),
            marker,
            split: false,
        }
    }

    #[test]
    fn slide_time_uses_containing_or_nearest_preceding_timed_speech() {
        let rows = [
            row(0, 0, true, false),
            row(100, 200, false, false),
            row(0, 0, false, true),
            row(300, 400, false, false),
        ];
        assert_eq!(transcript_row_for_time(&rows, 150), Some(1));
        assert_eq!(transcript_row_for_time(&rows, 250), Some(1));
        assert_eq!(transcript_row_for_time(&rows, 350), Some(3));
        assert_eq!(transcript_row_for_time(&rows, 50), None);
        assert_eq!(transcript_row_for_time(&[row(0, 0, true, false)], 10), None);
    }
}
